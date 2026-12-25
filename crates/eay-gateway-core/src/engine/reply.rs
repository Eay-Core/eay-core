//! Final chat turn: sends the prepared request upstream and records the exchange in the session.

use super::prepare::PreparedChat;
use super::tool_loop::ChatCall;
use super::*;

impl GatewayEngine {
    /// Runs the last upstream turn and persists the exchange when the request belongs to a session.
    pub(super) async fn finish_chat(&self, call: &ChatCall<'_>, body: &Value, team: &mut TeamRoot) -> Result<ChatReply, ChatError> {
        let (key, opts, prep): (Option<&VirtualKeyRecord>, &ChatOptions, &PreparedChat) = (call.key, call.opts, call.prep);
        let (run_id, parent_id) = (&call.run_id, &call.parent_id);
        let (req_model, media_req, usage_tags, agent_label) = (&prep.req_model, prep.media_req, &prep.usage_tags, &prep.agent_label);
        let session_key = prep.session_key.clone();
        let incoming_turns = prep.incoming_turns.clone();
        let reply = self
            .execute_chat_turn(
                key,
                body,
                req_model,
                run_id,
                parent_id.as_deref(),
                agent_label.as_deref(),
                media_req,
                usage_tags,
                opts.no_failover,
                opts.after_native.as_deref().unwrap_or_default(),
                None,
            )
            .await?;
        team.settle_chat(&reply);
        let Some(sid) = session_key else { return Ok(reply) };
        Ok(match reply {
            ChatReply::Json(reply_json) => {
                self.append_session_turn(&sid, &incoming_turns, &reply_json);
                ChatReply::Json(reply_json)
            }
            // Tee the stream; once it ends, fold what the client received into one reply and save it.
            ChatReply::Stream(frames) => {
                let seen = Arc::new(parking_lot::Mutex::new(String::new()));
                let (tee, tail_seen, engine) = (seen.clone(), seen, self.clone());
                let frames = frames
                    .map(move |item| {
                        if let Ok(b) = &item {
                            tee.lock().push_str(&String::from_utf8_lossy(b));
                        }
                        item
                    })
                    .chain(futures::stream::once(async move {
                        let sse = std::mem::take(&mut *tail_seen.lock());
                        let reply = aggregate_sse(&sse, (0, 0));
                        if sse_error(&sse).is_none() && session_reply_has_content(&reply) {
                            engine.append_session_turn(&sid, &incoming_turns, &reply);
                        }
                        Ok(Bytes::new())
                    }))
                    .boxed();
                ChatReply::Stream(frames)
            }
        })
    }
}

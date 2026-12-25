use super::{now, query_rows, GatewayStore, UsageEntry};
use crate::local_usage::Call;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

impl GatewayStore {
    // ---- Usage & Stats ---------------------------------------------
    pub fn list_usage(&self, limit: i64) -> Vec<Value> {
        let conn = self.conn.lock();
        query_rows(&conn, "SELECT id, ts, key_id, key_name, provider, model, input_tokens, output_tokens, duration_ms, status, status_code, error, streaming, agent, team, source, cached_tokens, account_id, app, saved_chars FROM usage ORDER BY ts DESC LIMIT ?1", params![limit], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "ts": r.get::<_, f64>(1)?,
                    "key_id": r.get::<_, Option<String>>(2)?,
                    "key_name": r.get::<_, Option<String>>(3)?,
                    "provider": r.get::<_, Option<String>>(4)?,
                    "model": r.get::<_, Option<String>>(5)?,
                    "input_tokens": r.get::<_, Option<i64>>(6)?.unwrap_or(0),
                    "output_tokens": r.get::<_, Option<i64>>(7)?.unwrap_or(0),
                    "duration_ms": r.get::<_, Option<i64>>(8)?.unwrap_or(0),
                    "status": r.get::<_, Option<String>>(9)?.unwrap_or_else(|| "success".to_string()),
                    "status_code": r.get::<_, Option<i64>>(10)?.unwrap_or(200),
                    "error": r.get::<_, Option<String>>(11)?,
                    "streaming": r.get::<_, Option<i64>>(12)?.unwrap_or(0) != 0,
                    "agent": r.get::<_, Option<String>>(13)?,
                    "team": r.get::<_, Option<String>>(14)?,
                    "source": r.get::<_, Option<String>>(15)?,
                    "cached_tokens": r.get::<_, Option<i64>>(16)?.unwrap_or(0),
                    "account_id": r.get::<_, Option<String>>(17)?,
                    "app": r.get::<_, Option<String>>(18)?,
                    "saved_chars": r.get::<_, Option<i64>>(19)?.unwrap_or(0),
                }))
            })
    }

    pub fn clear_usage(&self) -> Result<(), String> {
        // First, or an import would bring the cleared calls back.
        self.set_setting("usage_cleared_at", &now().to_string())?;
        self.conn.lock().execute("DELETE FROM usage", []).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn imported_stamp(&self, file: &str) -> Option<String> {
        self.conn.lock().query_row("SELECT stamp FROM usage_imports WHERE file = ?1", params![file], |r| r.get(0)).ok()
    }

    /// Adds calls an app made without the gateway, each one once, and notes that `file` was read. They have
    /// no key and no account, so budgets, rate limits and cooldowns never see them.
    pub(crate) fn save_local_usage(&self, app: &str, calls: &[Call], file: &str, stamp: &str) -> rusqlite::Result<usize> {
        let since = self.get_setting("usage_cleared_at").and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let conn = self.conn.lock();
        let tx = conn.unchecked_transaction()?;
        let mut added = 0;
        {
            let mut insert = tx.prepare(
                "INSERT OR IGNORE INTO usage (id, ts, provider, model, input_tokens, output_tokens, cached_tokens, cost, status, status_code, app, source)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'success', 200, ?3, ?3 || '-local')",
            )?;
            for c in calls.iter().filter(|c| c.ts >= since) {
                let cost = crate::pricing::cost(&c.model, c.input_tokens, c.output_tokens, c.cached_tokens, (0, 0));
                added += insert.execute(params![c.id, c.ts, app, c.model, c.input_tokens, c.output_tokens, c.cached_tokens, cost])?;
            }
        }
        tx.execute("INSERT OR REPLACE INTO usage_imports (file, stamp) VALUES (?1, ?2)", params![file, stamp])?;
        tx.commit()?;
        Ok(added)
    }

    pub fn record_usage(&self, u: &UsageEntry<'_>) {
        let conn = self.conn.lock();
        let id = format!("usg_{}", uuid::Uuid::new_v4().simple());
        let cost = u.model.map_or(0.0, |m| crate::pricing::cost(m, u.input_tokens, u.output_tokens, u.cached_tokens, u.cache_write_tokens));
        let agent = clip_usage_label(u.agent);
        let team = clip_usage_label(u.team);
        let project = clip_usage_label(u.project);
        let source = clip_usage_label(u.source);
        let app = clip_usage_label(u.app);
        let _ = conn.execute(
            "INSERT INTO usage (id, ts, key_id, key_name, provider, account_id, model, input_tokens, output_tokens, duration_ms, status, status_code, error, streaming, cached_tokens, cost, agent, team, project, source, cortex, cache_write_tokens, cache_write_1h_tokens, app, saved_chars, run) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
            params![
                id, now(), u.key_id, u.key_name, u.provider, u.account_id, u.model,
                u.input_tokens, u.output_tokens, u.duration_ms, u.status, u.status_code, u.error,
                i64::from(u.streaming), u.cached_tokens, cost, agent, team, project, source, u.cortex.map(i64::from),
                u.cache_write_tokens.0, u.cache_write_tokens.1, app, u.saved_chars as i64, u.run
            ],
        );
    }

    /// One finished agent run in a project folder: how many model turns it took, how many
    /// file-exploration tool calls it made, and the Core size it carried.
    #[allow(clippy::too_many_arguments)]
    pub fn record_cortex_run(
        &self,
        run: &str,
        project: &str,
        cortex: bool,
        turns: i64,
        file_reads: i64,
        cortex_calls: i64,
        core_tokens: i64,
    ) {
        let conn = self.conn.lock();
        let id = format!("crn_{}", uuid::Uuid::new_v4().simple());
        let _ = conn.execute(
            "INSERT INTO cortex_runs (id, ts, project, cortex, turns, file_reads, cortex_calls, core_tokens, run) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, now(), project, i64::from(cortex), turns, file_reads, cortex_calls, core_tokens, run],
        );
    }

    /// Cortex on vs off for one project since `since`: averages per request and per run. Compare the
    /// `run_*` numbers: Cortex makes fewer but larger requests, so the average request looks like a loss.
    /// They count every request of a run, subagents included, and leave out runs from before usage rows
    /// named their run.
    pub fn cortex_comparison(&self, project: &str, since: f64) -> Value {
        let conn = self.conn.lock();
        let side = |on: i64| -> Value {
            let req = conn
                .query_row(
                    "SELECT COUNT(*), AVG(COALESCE(input_tokens,0)), SUM(COALESCE(input_tokens,0)), SUM(COALESCE(cached_tokens,0)), SUM(COALESCE(cost,0))
                     FROM usage WHERE project = ?1 AND ts >= ?2 AND cortex = ?3 AND COALESCE(status_code,200) < 400",
                    params![project, since, on],
                    |r| {
                        let total_in = r.get::<_, Option<i64>>(2)?.unwrap_or(0);
                        let cached = r.get::<_, Option<i64>>(3)?.unwrap_or(0);
                        Ok(json!({
                            "requests": r.get::<_, i64>(0)?,
                            "avg_input_tokens": r.get::<_, Option<f64>>(1)?.unwrap_or(0.0).round(),
                            "cache_share": if total_in > 0 { cached as f64 / total_in as f64 } else { 0.0 },
                            "cost": r.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
                        }))
                    },
                )
                .unwrap_or_else(|_| json!({}));
            let runs = conn
                .query_row(
                    "SELECT COUNT(*), AVG(turns), AVG(file_reads), AVG(cortex_calls), AVG(core_tokens)
                     FROM cortex_runs WHERE project = ?1 AND ts >= ?2 AND cortex = ?3",
                    params![project, since, on],
                    |r| {
                        Ok(json!({
                            "runs": r.get::<_, i64>(0)?,
                            "avg_turns": r.get::<_, Option<f64>>(1)?.unwrap_or(0.0),
                            "avg_file_reads": r.get::<_, Option<f64>>(2)?.unwrap_or(0.0),
                            "avg_cortex_calls": r.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
                            "avg_core_tokens": r.get::<_, Option<f64>>(4)?.unwrap_or(0.0).round(),
                        }))
                    },
                )
                .unwrap_or_else(|_| json!({}));
            let per_run = conn
                .query_row(
                    "SELECT COUNT(*), AVG(input), AVG(input - cached), AVG(cost) FROM (
                       SELECT SUM(COALESCE(input_tokens,0)) AS input, SUM(COALESCE(cached_tokens,0)) AS cached, SUM(COALESCE(cost,0)) AS cost
                       FROM usage WHERE project = ?1 AND run IN (SELECT run FROM cortex_runs WHERE project = ?1 AND ts >= ?2 AND cortex = ?3)
                       GROUP BY run)",
                    params![project, since, on],
                    |r| {
                        Ok(json!({
                            "measured_runs": r.get::<_, i64>(0)?,
                            "run_input_tokens": r.get::<_, Option<f64>>(1)?.unwrap_or(0.0).round(),
                            "run_uncached_input_tokens": r.get::<_, Option<f64>>(2)?.unwrap_or(0.0).round(),
                            "run_cost": r.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
                        }))
                    },
                )
                .unwrap_or_else(|_| json!({}));
            let mut v = req;
            for part in [runs, per_run] {
                if let (Some(a), Some(b)) = (v.as_object_mut(), part.as_object()) {
                    a.extend(b.clone());
                }
            }
            v
        };
        let (on, off) = (side(1), side(0));
        let saved = |field: &str, count: &str| -> Option<f64> {
            let (a, b) = (on[field].as_f64()?, off[field].as_f64()?);
            (b > 0.0 && on[count].as_i64().unwrap_or(0) > 0).then(|| ((b - a) / b * 100.0).round())
        };
        let pct = |field: &str| saved(field, "requests");
        let run_pct = |field: &str| saved(field, "measured_runs");
        json!({
            "on": on,
            "off": off,
            "savings_pct": {
                "run_input_tokens": run_pct("run_input_tokens"),
                "run_uncached_input_tokens": run_pct("run_uncached_input_tokens"),
                "run_cost": run_pct("run_cost"),
                "input_tokens": pct("avg_input_tokens"),
                "file_reads": pct("avg_file_reads"),
                "turns": pct("avg_turns"),
            },
            "has_baseline": off["requests"].as_i64().unwrap_or(0) > 0,
        })
    }

    /// Tokens per account per local day for the last `days` days (oldest first, today last).
    pub fn daily_tokens_by_account(&self, days: u32, utc_offset_secs: i64) -> HashMap<String, Vec<i64>> {
        let conn = self.conn.lock();
        let today = (now() as i64 + utc_offset_secs).div_euclid(86_400);
        let first = today - i64::from(days.max(1)) + 1;
        let rows = query_rows(
            &conn,
            "SELECT account_id, CAST((ts + ?1) / 86400 AS INTEGER) AS d, SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0))
             FROM usage WHERE account_id IS NOT NULL AND account_id != '' AND (ts + ?1) >= ?2 * 86400 GROUP BY account_id, d",
            params![utc_offset_secs, first],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        );
        let mut out: HashMap<String, Vec<i64>> = HashMap::new();
        for (account_id, day, tokens) in rows {
            let idx = day - first;
            if (0..i64::from(days.max(1))).contains(&idx) {
                out.entry(account_id).or_insert_with(|| vec![0; days.max(1) as usize])[idx as usize] += tokens;
            }
        }
        out
    }

    /// Tokens per provider per local day for the last `days` days (oldest first, today last).
    /// `utc_offset_secs` shifts unix time to the caller's local day.
    pub fn daily_tokens_by_provider(&self, days: u32, utc_offset_secs: i64) -> HashMap<String, Vec<i64>> {
        let conn = self.conn.lock();
        let today = (now() as i64 + utc_offset_secs).div_euclid(86_400);
        let first = today - i64::from(days.max(1)) + 1;
        let rows = query_rows(
            &conn,
            "SELECT provider, CAST((ts + ?1) / 86400 AS INTEGER) AS d, SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0))
             FROM usage WHERE provider IS NOT NULL AND (ts + ?1) >= ?2 * 86400 GROUP BY provider, d",
            params![utc_offset_secs, first],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        );
        let mut out: HashMap<String, Vec<i64>> = HashMap::new();
        for (provider, day, tokens) in rows {
            let idx = day - first;
            if (0..i64::from(days.max(1))).contains(&idx) {
                out.entry(provider).or_insert_with(|| vec![0; days.max(1) as usize])[idx as usize] += tokens;
            }
        }
        out
    }

    /// Request log rollup for charts: per-day totals, latest requests and top models.
    /// `days` None covers all history; days are local per `utc_offset_secs`. `app` narrows every list
    /// except `apps` to one app; an empty string means the rows with no known app.
    pub fn analytics(&self, days: Option<u32>, utc_offset_secs: i64, app: Option<&str>) -> Value {
        let conn = self.conn.lock();
        let since = days.map_or(0.0, |d| {
            let today = (now() as i64 + utc_offset_secs).div_euclid(86_400);
            ((today - i64::from(d.max(1)) + 1) * 86_400 - utc_offset_secs) as f64
        });
        let days_json = query_rows(
            &conn,
            "SELECT CAST((ts + ?1) / 86400 AS INTEGER) AS d, COUNT(*), SUM(COALESCE(input_tokens,0)), SUM(COALESCE(output_tokens,0)),
                    SUM(COALESCE(cached_tokens,0)), SUM(COALESCE(cost,0)),
                    SUM(CASE WHEN status_code < 400 THEN COALESCE(saved_chars,0) ELSE 0 END)
             FROM usage WHERE ts >= ?2 AND (?3 IS NULL OR COALESCE(app,'') = ?3) GROUP BY d ORDER BY d",
            params![utc_offset_secs, since, app],
            |r| {
                Ok(json!({
                    "date": chrono::DateTime::from_timestamp(r.get::<_, i64>(0)? * 86_400, 0).map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default(),
                    "requests": r.get::<_, i64>(1)?, "input": r.get::<_, i64>(2)?, "output": r.get::<_, i64>(3)?,
                    "cached": r.get::<_, i64>(4)?, "cost": r.get::<_, f64>(5)?,
                    // About four characters to a token.
                    "saved_estimate": r.get::<_, i64>(6)? / 4,
                }))
            },
        );
        let recent = query_rows(
            &conn,
            "SELECT ts, COALESCE(model,'auto'), COALESCE(provider,''), COALESCE(input_tokens,0), COALESCE(output_tokens,0), COALESCE(status_code,200),
                    COALESCE(cost,0)
             FROM usage WHERE (?1 IS NULL OR COALESCE(app,'') = ?1) ORDER BY ts DESC LIMIT 20",
            params![app],
            |r| {
                Ok(json!({
                    "ts": r.get::<_, f64>(0)?, "model": r.get::<_, String>(1)?, "provider": r.get::<_, String>(2)?,
                    "input": r.get::<_, i64>(3)?, "output": r.get::<_, i64>(4)?, "ok": r.get::<_, i64>(5)? < 400,
                    "cost": r.get::<_, f64>(6)?,
                }))
            },
        );
        let today_start = ((now() as i64 + utc_offset_secs).div_euclid(86_400) * 86_400 - utc_offset_secs) as f64;
        let top = query_rows(
            &conn,
            "SELECT COALESCE(model,'auto'), COALESCE(provider,''), SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0)) AS tok, SUM(COALESCE(cost,0))
             FROM usage WHERE ts >= ?1 AND (?2 IS NULL OR COALESCE(app,'') = ?2) GROUP BY model, provider ORDER BY tok DESC LIMIT 8",
            params![today_start, app],
            |r| Ok(json!({ "model": r.get::<_, String>(0)?, "provider": r.get::<_, String>(1)?, "tokens": r.get::<_, i64>(2)?, "cost": r.get::<_, f64>(3)? })),
        );
        let models = query_rows(
            &conn,
            "SELECT COALESCE(model,'auto'), COALESCE(provider,''), SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0)) AS tok, SUM(COALESCE(cost,0))
             FROM usage WHERE ts >= ?1 AND (?2 IS NULL OR COALESCE(app,'') = ?2) GROUP BY model, provider ORDER BY tok DESC LIMIT 12",
            params![since, app],
            |r| Ok(json!({ "model": r.get::<_, String>(0)?, "provider": r.get::<_, String>(1)?, "tokens": r.get::<_, i64>(2)?, "cost": r.get::<_, f64>(3)? })),
        );
        // `top_models` covers today only; `models` covers the requested range.
        // `agents` and `teams` skip rows logged before those columns existed.
        let agent_rows = query_rows(
            &conn,
            "SELECT agent, COALESCE(provider,''), COALESCE(model,'auto'), COUNT(*),
                    SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0)), SUM(COALESCE(cost,0))
             FROM usage WHERE ts >= ?1 AND agent IS NOT NULL AND agent != '' AND (?2 IS NULL OR COALESCE(app,'') = ?2)
             GROUP BY agent, provider, model",
            params![since, app],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, f64>(5)?,
                ))
            },
        );
        // Every app of the range, so a client can list them while the rest is filtered to one.
        let app_rows = query_rows(
            &conn,
            "SELECT COALESCE(app,''), COALESCE(provider,''), COALESCE(model,'auto'), COUNT(*),
                    SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0)), SUM(COALESCE(cost,0))
             FROM usage WHERE ts >= ?1 GROUP BY 1, 2, 3",
            params![since],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        );
        let team_rows = query_rows(
            &conn,
            "SELECT team, COALESCE(agent,''), COALESCE(provider,''), COALESCE(model,'auto'), COUNT(*),
                    SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0)), SUM(COALESCE(cost,0))
             FROM usage WHERE ts >= ?1 AND team IS NOT NULL AND team != '' AND (?2 IS NULL OR COALESCE(app,'') = ?2)
             GROUP BY team, agent, provider, model",
            params![since, app],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, f64>(6)?,
                ))
            },
        );
        let agents = fold_named("agent", agent_rows);
        let apps = fold_named("app", app_rows);
        let teams = fold_teams(&conn, team_rows);
        json!({ "days": days_json, "recent": recent, "top_models": top, "models": models, "agents": agents, "teams": teams, "apps": apps })
    }

    /// One project's usage since `since` (unix seconds, 0 = all time): totals, plus per model,
    /// per agent and per team, each with requests, tokens and estimated cost.
    pub fn project_usage(&self, project: &str, since: f64) -> Value {
        let conn = self.conn.lock();
        let totals = conn
            .query_row(
                "SELECT COUNT(*), SUM(COALESCE(input_tokens,0)), SUM(COALESCE(output_tokens,0)), SUM(COALESCE(cached_tokens,0)),
                        SUM(COALESCE(cost,0)), SUM(CASE WHEN COALESCE(status_code,200) >= 400 THEN 1 ELSE 0 END)
                 FROM usage WHERE project = ?1 AND ts >= ?2",
                params![project, since],
                |r| {
                    Ok(json!({
                        "requests": r.get::<_, i64>(0)?, "input_tokens": r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                        "output_tokens": r.get::<_, Option<i64>>(2)?.unwrap_or(0), "cached_tokens": r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                        "cost": r.get::<_, Option<f64>>(4)?.unwrap_or(0.0), "errors": r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    }))
                },
            )
            .unwrap_or_else(|_| json!({}));
        let models = query_rows(
            &conn,
            "SELECT COALESCE(model,''), COALESCE(provider,''), COUNT(*),
                    SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0)) AS tok,
                    SUM(COALESCE(cost,0))
             FROM usage
             WHERE project = ?1 AND ts >= ?2 AND COALESCE(model,'') != ''
             GROUP BY model, provider
             ORDER BY tok DESC
             LIMIT 50",
            params![project, since],
            |r| {
                let model = r.get::<_, String>(0)?;
                let provider = r.get::<_, String>(1)?;
                Ok(json!({
                    "name": model,
                    "model": model,
                    "provider": provider,
                    "requests": r.get::<_, i64>(2)?,
                    "tokens": r.get::<_, i64>(3)?,
                    "cost": r.get::<_, f64>(4)?,
                }))
            },
        );
        let agents = query_rows(
            &conn,
            "SELECT agent, COUNT(*),
                    SUM(COALESCE(input_tokens,0) + COALESCE(output_tokens,0)) AS tok,
                    SUM(COALESCE(cost,0))
             FROM usage
             WHERE project = ?1 AND ts >= ?2 AND COALESCE(agent,'') != ''
             GROUP BY agent
             ORDER BY tok DESC
             LIMIT 50",
            params![project, since],
            |r| {
                let agent = r.get::<_, String>(0)?;
                Ok(json!({
                    "name": agent,
                    "agent": agent,
                    "requests": r.get::<_, i64>(1)?,
                    "tokens": r.get::<_, i64>(2)?,
                    "cost": r.get::<_, f64>(3)?,
                }))
            },
        );
        let teams = query_rows(
            &conn,
            "SELECT u.team, COALESCE(t.name, u.team), COUNT(*),
                    SUM(COALESCE(u.input_tokens,0) + COALESCE(u.output_tokens,0)) AS tok,
                    SUM(COALESCE(u.cost,0))
             FROM usage u
             LEFT JOIN teams t ON t.id = u.team
             WHERE u.project = ?1 AND u.ts >= ?2 AND COALESCE(u.team,'') != ''
             GROUP BY u.team
             ORDER BY tok DESC
             LIMIT 50",
            params![project, since],
            |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "requests": r.get::<_, i64>(2)?,
                    "tokens": r.get::<_, i64>(3)?,
                    "cost": r.get::<_, f64>(4)?,
                }))
            },
        );
        json!({ "totals": totals, "models": models, "agents": agents, "teams": teams })
    }

    pub fn get_stats(&self) -> Value {
        let conn = self.conn.lock();
        let mut stats = json!({
            "requests": 0,
            "input_tokens": 0,
            "cached_tokens": 0,
            "output_tokens": 0,
            "errors": 0,
            "active_keys": 0,
            "connected_providers": 0,
        });

        let _ = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(cached_tokens), 0), COALESCE(SUM(output_tokens), 0), COALESCE(SUM(CASE WHEN status = 'error' OR status_code >= 400 THEN 1 ELSE 0 END), 0) FROM usage",
            [],
            |r| {
                stats["requests"] = json!(r.get::<_, i64>(0)?);
                stats["input_tokens"] = json!(r.get::<_, i64>(1)?);
                stats["cached_tokens"] = json!(r.get::<_, i64>(2)?);
                stats["output_tokens"] = json!(r.get::<_, i64>(3)?);
                stats["errors"] = json!(r.get::<_, i64>(4)?);
                Ok(())
            },
        );

        let active_keys: i64 = conn.query_row("SELECT COUNT(*) FROM keys WHERE enabled = 1", [], |r| r.get(0)).unwrap_or(0);
        stats["active_keys"] = json!(active_keys);

        let mut connected_count: i64 = conn
            .query_row("SELECT COUNT(DISTINCT id) FROM providers WHERE api_key IS NOT NULL AND api_key != '' AND enabled = 1", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);
        let accounts_count: i64 =
            conn.query_row("SELECT COUNT(DISTINCT provider) FROM accounts WHERE enabled = 1", [], |r| r.get(0)).unwrap_or(0);
        connected_count += accounts_count;
        stats["connected_providers"] = json!(connected_count);

        stats
    }
}

const USAGE_GROUP_CAP: usize = 30;
const USAGE_MODEL_CAP: usize = 8;

fn clip_usage_label(raw: Option<&str>) -> Option<String> {
    let label: String = raw?.trim().chars().take(64).collect();
    if label.is_empty() {
        None
    } else {
        Some(label)
    }
}

struct ModelUse {
    provider: String,
    model: String,
    requests: i64,
    tokens: i64,
    cost: f64,
}

fn push_model(models: &mut Vec<ModelUse>, provider: String, model: String, requests: i64, tokens: i64, cost: f64) {
    if let Some(found) = models.iter_mut().find(|m| m.provider == provider && m.model == model) {
        found.requests += requests;
        found.tokens += tokens;
        found.cost += cost;
        return;
    }
    models.push(ModelUse { provider, model, requests, tokens, cost });
}

fn model_json(models: &mut Vec<ModelUse>) -> Vec<Value> {
    models.sort_by(|a, b| b.tokens.cmp(&a.tokens).then(a.model.cmp(&b.model)).then(a.provider.cmp(&b.provider)));
    models.truncate(USAGE_MODEL_CAP);
    models
        .iter()
        .map(|m| json!({ "provider": m.provider, "model": m.model, "requests": m.requests, "tokens": m.tokens, "cost": m.cost }))
        .collect()
}

/// Groups rows by their first column, written as `field` (null when blank).
fn fold_named(field: &str, rows: Vec<(String, String, String, i64, i64, f64)>) -> Vec<Value> {
    let mut names: Vec<String> = Vec::new();
    let mut groups: HashMap<String, (i64, i64, f64, Vec<ModelUse>)> = HashMap::new();
    for (name, provider, model, requests, tokens, cost) in rows {
        let entry = groups.entry(name.clone()).or_insert_with(|| {
            names.push(name);
            (0, 0, 0.0, Vec::new())
        });
        entry.0 += requests;
        entry.1 += tokens;
        entry.2 += cost;
        push_model(&mut entry.3, provider, model, requests, tokens, cost);
    }
    let mut ranked: Vec<_> = names
        .into_iter()
        .filter_map(|name| {
            let (requests, tokens, cost, mut models) = groups.remove(&name)?;
            let models = model_json(&mut models);
            let label = Some(&name).filter(|n| !n.is_empty());
            let row = json!({ (field): label, "requests": requests, "tokens": tokens, "cost": cost, "models": models });
            Some((tokens, name, row))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    ranked.truncate(USAGE_GROUP_CAP);
    ranked.into_iter().map(|(_, _, row)| row).collect()
}

fn fold_teams(conn: &Connection, rows: Vec<(String, String, String, String, i64, i64, f64)>) -> Vec<Value> {
    struct TeamAcc {
        requests: i64,
        tokens: i64,
        cost: f64,
        agents: HashMap<String, (i64, i64, f64)>,
        models: Vec<ModelUse>,
    }
    let mut ids: Vec<String> = Vec::new();
    let mut groups: HashMap<String, TeamAcc> = HashMap::new();
    for (team, agent, provider, model, requests, tokens, cost) in rows {
        let entry = groups.entry(team.clone()).or_insert_with(|| {
            ids.push(team);
            TeamAcc { requests: 0, tokens: 0, cost: 0.0, agents: HashMap::new(), models: Vec::new() }
        });
        entry.requests += requests;
        entry.tokens += tokens;
        entry.cost += cost;
        if !agent.is_empty() {
            let speaker = entry.agents.entry(agent).or_insert((0, 0, 0.0));
            speaker.0 += requests;
            speaker.1 += tokens;
            speaker.2 += cost;
        }
        push_model(&mut entry.models, provider, model, requests, tokens, cost);
    }
    let mut ranked = Vec::new();
    for id in ids {
        let Some(team) = groups.remove(&id) else { continue };
        let name: String = conn.query_row("SELECT name FROM teams WHERE id = ?1", params![id], |r| r.get(0)).unwrap_or_else(|_| id.clone());
        ranked.push((team.tokens, id, name, team));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    ranked.truncate(USAGE_GROUP_CAP);
    ranked
        .into_iter()
        .map(|(_, id, name, mut team)| {
            let mut agents: Vec<_> = team.agents.into_iter().collect();
            agents.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(&b.0)));
            agents.truncate(USAGE_GROUP_CAP);
            let agents: Vec<_> = agents
                .into_iter()
                .map(|(agent, (requests, tokens, cost))| json!({ "agent": agent, "requests": requests, "tokens": tokens, "cost": cost }))
                .collect();
            json!({
                "id": id,
                "name": name,
                "requests": team.requests,
                "tokens": team.tokens,
                "cost": team.cost,
                "agents": agents,
                "models": model_json(&mut team.models),
            })
        })
        .collect()
}

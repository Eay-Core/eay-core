use super::super::{now, query_rows, AgentProfile, GatewayStore, SkillRecord, TeamRecord};
use rusqlite::params;
use uuid::Uuid;

impl GatewayStore {
    // ---- Skills (Context Presets) ----------------------------------
    pub fn list_skills(&self) -> Vec<SkillRecord> {
        let conn = self.conn.lock();
        query_rows(&conn, "SELECT name, description, prompt, enabled, updated_at, source FROM skills ORDER BY name ASC", [], |r| {
            let src: Option<String> = r.get(5).ok();
            Ok(SkillRecord {
                name: r.get(0)?,
                description: r.get(1)?,
                prompt: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                updated_at: r.get(4)?,
                source: src.filter(|s| !s.trim().is_empty()),
            })
        })
    }

    pub fn get_skill(&self, name: &str) -> Option<SkillRecord> {
        let conn = self.conn.lock();
        conn.query_row("SELECT name, description, prompt, enabled, updated_at, source FROM skills WHERE name = ?1", params![name], |r| {
            let src: Option<String> = r.get(5).ok();
            Ok(SkillRecord {
                name: r.get(0)?,
                description: r.get(1)?,
                prompt: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                updated_at: r.get(4)?,
                source: src.filter(|s| !s.trim().is_empty()),
            })
        })
        .ok()
    }

    pub fn save_skill(
        &self,
        name: &str,
        description: &str,
        prompt: &str,
        enabled: bool,
        source: Option<&str>,
    ) -> Result<SkillRecord, String> {
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("Skill name must be non-empty and use only letters, digits, '-' or '_'".into());
        }
        let prompt_trimmed = prompt.trim();
        if prompt_trimmed.is_empty() {
            return Err("Skill prompt cannot be empty".into());
        }
        let updated_at = now();
        let src_clean = source.map(|s| s.trim()).filter(|s| !s.is_empty());
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO skills (name, description, prompt, enabled, updated_at, source)
             VALUES (?1, ?2, ?3, ?4, ?5, COALESCE(?6, ''))
             ON CONFLICT(name) DO UPDATE SET
               description = excluded.description,
               prompt = excluded.prompt,
               enabled = excluded.enabled,
               updated_at = excluded.updated_at,
               source = CASE WHEN excluded.source != '' THEN excluded.source ELSE skills.source END",
            params![name, description.trim(), prompt_trimmed, i64::from(enabled), updated_at, src_clean],
        )
        .map_err(|e| e.to_string())?;
        Ok(SkillRecord {
            name: name.to_string(),
            description: description.trim().to_string(),
            prompt: prompt_trimmed.to_string(),
            enabled,
            updated_at,
            source: src_clean.map(String::from),
        })
    }

    /// Seeds standard Matt Pocock planning & engineering skills (`github.com/mattpocock/skills`)
    /// using `INSERT OR IGNORE` so first-time users immediately have battle-tested workflow skills
    /// without ever overwriting user customizations.
    pub fn seed_default_skills(&self) {
        const DEFAULTS: &[(&str, &str, &str)] = &[
            (
                "to-tickets",
                "Break a plan, spec, or conversation into tracer-bullet vertical-slice tickets with acceptance criteria and blocking edges.",
                "Break the requested feature, plan, or spec into crisp vertical-slice tracer-bullet tickets. Each ticket must deliver an independently verifiable end-to-end slice, declare explicit acceptance criteria, and list upstream blocking ticket dependencies so unblocked frontier tasks can run in parallel. Whenever the built-in eay_tasks tools are available, directly create the tickets in the project board using create_task and wire blocking dependencies with link_blocker instead of writing scratch Markdown files.",
            ),
            (
                "to-spec",
                "Synthesize the current conversation and codebase understanding into a concrete architecture and implementation specification.",
                "Synthesize the conversation context and codebase architecture into a clear, decision-complete specification covering: Problem Statement, Solution, User Stories, Implementation Decisions, Testing Strategy, and Out of Scope. Do not interview; capture decisions concretely.",
            ),
            (
                "grill-me",
                "Relentless structured interview to stress-test a plan, design, or decision before writing code.",
                "Interview the user relentlessly about every branch of the design tree until reaching shared understanding. Resolve ambiguities one focused question at a time, challenge hidden assumptions, and inspect the codebase whenever a question can be answered directly from source.",
            ),
            (
                "grill-with-docs",
                "Relentless design interview paired with domain modeling (ADRs and glossary documentation).",
                "Combine structured design grilling with domain modeling: resolve architectural trade-offs through targeted questions while capturing durable vocabulary (GLOSSARY.md) and architectural decision records (ADRs) so design rationale persists.",
            ),
            (
                "implement-spec",
                "Implement a written spec and its linked vertical-slice tickets step-by-step with verification.",
                "Implement the provided specification and its linked tickets methodically on a dedicated branch. Respect blocking dependencies, keep each slice self-contained and tested, and verify formatting, linting, and tests before marking each ticket ready for review.",
            ),
            (
                "tdd",
                "Test-driven development using red-green-refactor vertical slices.",
                "Follow strict Red-Green-Refactor TDD: write one failing behavioral test for the next requirement, implement the minimal clean code to make it pass, then refactor while keeping all tests green. Test observable behavior rather than private implementation details.",
            ),
            (
                "code-review",
                "Dual-axis code review checking both repository coding standards and originating spec compliance.",
                "Review the diff along two axes: (1) Standards — adherence to repository conventions, error handling, security, and maintainability; (2) Spec — whether every acceptance criterion and edge case in the originating ticket/spec is satisfied.",
            ),
            (
                "diagnosing-bugs",
                "Systematic root-cause diagnosis loop for hard bugs and performance regressions.",
                "Diagnose bugs scientifically: reproduce reliably first, form falsifiable hypotheses, inspect logs/state/instrumentation to isolate the root cause, apply the minimal targeted fix, and add a regression test proving the failure cannot recur.",
            ),
        ];

        let ts = now();
        let conn = self.conn.lock();
        for (name, desc, prompt) in DEFAULTS {
            let _ = conn.execute(
                "INSERT OR IGNORE INTO skills (name, description, prompt, enabled, updated_at, source)
                 VALUES (?1, ?2, ?3, 1, ?4, 'mattpocock/skills')",
                params![name, desc, prompt, ts],
            );
        }
    }

    pub fn toggle_skill(&self, name: &str) -> Result<SkillRecord, String> {
        let conn = self.conn.lock();
        conn.execute("UPDATE skills SET enabled = 1 - enabled, updated_at = ?1 WHERE name = ?2", params![now(), name])
            .map_err(|e| e.to_string())?;
        drop(conn);
        self.get_skill(name).ok_or_else(|| "Skill not found".to_string())
    }

    pub fn delete_skill(&self, name: &str) -> Result<bool, String> {
        let conn = self.conn.lock();
        let rows = conn.execute("DELETE FROM skills WHERE name = ?1", params![name]).map_err(|e| e.to_string())?;
        Ok(rows > 0)
    }

    // ---- Agents (Personality Profiles) -----------------------------
    pub fn list_agents(&self) -> Vec<AgentProfile> {
        let conn = self.conn.lock();
        query_rows(
            &conn,
            "SELECT name, description, model, skills, personality, temperature, max_tokens, enabled, updated_at, tool_policy, mcp FROM agents ORDER BY name ASC",
            [],
            |r| {
                let skills_json: String = r.get(3)?;
                let skills: Vec<String> = serde_json::from_str(&skills_json).unwrap_or_default();
                let max_tokens: Option<i64> = r.get(6)?;
                Ok(AgentProfile {
                    name: r.get(0)?,
                    description: r.get(1)?,
                    model: r.get(2)?,
                    skills,
                    mcp: serde_json::from_str(&r.get::<_, String>(10)?).unwrap_or_default(),
                    personality: r.get(4)?,
                    temperature: r.get(5)?,
                    max_tokens: max_tokens.and_then(|v| u64::try_from(v).ok()),
                    tool_policy: r.get::<_, Option<String>>(9)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
                    enabled: r.get::<_, i64>(7)? != 0,
                    updated_at: r.get(8)?,
                })
            },
        )
    }

    pub fn get_agent(&self, name: &str) -> Option<AgentProfile> {
        self.list_agents().into_iter().find(|a| a.name == name)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_agent(
        &self,
        name: &str,
        description: &str,
        model: &str,
        skills: &[String],
        personality: &str,
        temperature: Option<f64>,
        max_tokens: Option<u64>,
        tool_policy: &crate::mcp::ToolPolicy,
        enabled: bool,
        mcp: &[String],
    ) -> Result<AgentProfile, String> {
        tool_policy.validate()?;
        let mcp = clean_mcp_names(mcp)?;
        let policy_json = if tool_policy.is_empty() { None } else { Some(serde_json::to_string(tool_policy).map_err(|e| e.to_string())?) };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("Agent name must be non-empty and use only letters, digits, '-' or '_'".into());
        }
        let model = if model.trim().is_empty() { "auto" } else { model.trim() };
        let skills_json = serde_json::to_string(skills).map_err(|e| e.to_string())?;
        let mcp_json = serde_json::to_string(&mcp).map_err(|e| e.to_string())?;
        let updated_at = now();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR REPLACE INTO agents (name, description, model, skills, personality, temperature, max_tokens, enabled, updated_at, tool_policy, mcp) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                name,
                description.trim(),
                model,
                skills_json,
                personality.trim(),
                temperature,
                max_tokens.map(|v| v as i64),
                i64::from(enabled),
                updated_at,
                policy_json,
                mcp_json,
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(AgentProfile {
            name: name.to_string(),
            description: description.trim().to_string(),
            model: model.to_string(),
            skills: skills.to_vec(),
            mcp,
            personality: personality.trim().to_string(),
            temperature,
            max_tokens,
            tool_policy: tool_policy.clone(),
            enabled,
            updated_at,
        })
    }

    pub fn delete_agent(&self, name: &str) -> Result<bool, String> {
        if name == crate::control::ASSISTANT_AGENT {
            return Err("The workspace assistant is built in and cannot be deleted".into());
        }
        let conn = self.conn.lock();
        let rows = conn.execute("DELETE FROM agents WHERE name = ?1", params![name]).map_err(|e| e.to_string())?;
        Ok(rows > 0)
    }

    pub fn toggle_agent(&self, name: &str) -> Result<AgentProfile, String> {
        if name == crate::control::ASSISTANT_AGENT {
            return Err("The workspace assistant is built in and cannot be turned off".into());
        }
        let conn = self.conn.lock();
        conn.execute("UPDATE agents SET enabled = 1 - enabled, updated_at = ?1 WHERE name = ?2", params![now(), name])
            .map_err(|e| e.to_string())?;
        drop(conn);
        self.get_agent(name).ok_or_else(|| "Agent not found".to_string())
    }

    // ---- Teams (a roster of agents the user assembled) -------------
    pub fn list_teams(&self) -> Vec<TeamRecord> {
        let conn = self.conn.lock();
        query_rows(&conn, "SELECT id, name, lead, members, updated_at, project FROM teams ORDER BY name ASC, id ASC", [], |r| {
            Ok(TeamRecord {
                id: r.get(0)?,
                name: r.get(1)?,
                lead: r.get(2)?,
                members: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                project: r.get(5)?,
                updated_at: r.get(4)?,
            })
        })
    }

    pub fn get_team(&self, id: &str) -> Option<TeamRecord> {
        self.list_teams().into_iter().find(|t| t.id == id)
    }

    /// Saves a roster. `id` of `None` creates `tm_…`. An existing id is updated, so the name can
    /// change without breaking sessions. Every member must already be a saved agent. An empty
    /// `lead` uses the first member. Names may repeat; the id is what a session stores.
    pub fn save_team(&self, id: Option<&str>, name: &str, lead: &str, members: &[String]) -> Result<TeamRecord, String> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("Team name must be non-empty and use only letters, digits, '-' or '_'".into());
        }
        let mut roster = Vec::new();
        for raw in members {
            let member = raw.trim();
            if member.is_empty() || roster.iter().any(|m: &String| m == member) {
                continue;
            }
            if self.get_agent(member).is_none() {
                return Err(format!("No agent named '{member}'"));
            }
            if roster.len() == 12 {
                return Err("A team can have at most 12 agents".into());
            }
            roster.push(member.to_string());
        }
        if roster.is_empty() {
            return Err("A team needs at least one agent".into());
        }
        let lead = if lead.trim().is_empty() { roster[0].clone() } else { lead.trim().to_string() };
        if !roster.iter().any(|m| m == &lead) {
            return Err("The lead must be one of the team's agents".into());
        }
        let id = match id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(existing) => {
                if self.get_team(existing).is_none() {
                    return Err(format!("Team '{existing}' not found"));
                }
                existing.to_string()
            }
            None => format!("tm_{}", &Uuid::new_v4().simple().to_string()[..12]),
        };
        let members_json = serde_json::to_string(&roster).map_err(|e| e.to_string())?;
        let updated_at = now();
        let conn = self.conn.lock();
        // Keep the project link when an existing roster is edited (INSERT OR REPLACE would drop it).
        conn.execute(
            "INSERT OR REPLACE INTO teams (id, name, lead, members, updated_at, project) VALUES (?1, ?2, ?3, ?4, ?5, (SELECT project FROM teams WHERE id = ?1))",
            params![id, name, lead, members_json, updated_at],
        )
        .map_err(|e| e.to_string())?;
        let project = conn.query_row("SELECT project FROM teams WHERE id = ?1", params![id], |r| r.get(0)).ok().flatten();
        Ok(TeamRecord { id, name: name.to_string(), lead, members: roster, project, updated_at })
    }

    pub fn delete_team(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock();
        let rows = conn.execute("DELETE FROM teams WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
        Ok(rows > 0)
    }
}

/// Names of MCP servers an agent may use. `*` means every enabled server. Duplicates are dropped.
fn clean_mcp_names(names: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for raw in names {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        if name != "*" && !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("MCP server name '{name}' must use only letters, digits, '-' or '_'"));
        }
        if out.iter().any(|s: &String| s == name) {
            continue;
        }
        if out.len() == 20 {
            return Err("An agent can list at most 20 MCP servers".into());
        }
        out.push(name.to_string());
    }
    Ok(out)
}

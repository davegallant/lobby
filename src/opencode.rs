//! opencode sessions, read from opencode's SQLite database.
//!
//! One database holds every session, so a session's `path` is the database
//! path with the session id appended: `<db>/<id>`. It names the session but
//! is never opened as a file. Subagent and archived sessions are left out.
//! Only top-level rows are read to list sessions; whole conversations are
//! read for the full view and search.

use crate::sessions::{self, Agent, Msg, Session};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// opencode's title before it names a session: "New session - <time>".
const FALLBACK_TITLES: &[&str] = &["New session", "Child session"];

fn open(db: &Path) -> Option<Connection> {
    if !db.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let c = Connection::open_with_flags(db, flags).ok()?;
    c.busy_timeout(Duration::from_millis(500)).ok()?;
    Some(c)
}

/// The database and session id a session path names.
fn split(path: &Path) -> Option<(&Path, &str)> {
    Some((path.parent()?, path.file_name()?.to_str()?))
}

fn time(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

/// Every listed session: its path, when it last changed, and its latest
/// message number, so a new message counts as a change even within one
/// millisecond.
pub fn scan(home: &Path) -> Vec<(PathBuf, SystemTime, u64)> {
    let db = crate::paths::opencode_db(home);
    let Some(c) = open(&db) else {
        return Vec::new();
    };
    let rows = c
        .prepare(
            "SELECT s.id, s.time_updated,
                    (SELECT MAX(seq) FROM session_message m WHERE m.session_id = s.id)
             FROM session_v2 s
             WHERE s.parent_id IS NULL AND s.time_archived IS NULL",
        )
        .and_then(|mut q| {
            q.query_map([], |r| {
                let id: String = r.get(0)?;
                let updated: i64 = r.get(1)?;
                let seq: Option<i64> = r.get(2)?;
                Ok((db.join(id), time(updated), seq.unwrap_or(0).max(0) as u64))
            })?
            .collect::<Result<Vec<_>, _>>()
        });
    rows.unwrap_or_default()
}

/// The prompt a user message carries, if it is worth showing.
fn user_text(data: &str) -> Option<String> {
    let v: Value = serde_json::from_str(data).ok()?;
    let text = v["text"].as_str()?.trim().to_string();
    (!sessions::is_noise(&text)).then_some(text)
}

fn assistant_text(data: &str) -> Option<String> {
    let v: Value = serde_json::from_str(data).ok()?;
    let text = v["content"]
        .as_array()?
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The first user prompt found, reading in `order` ("ASC" or "DESC").
fn prompt(c: &Connection, id: &str, order: &str) -> Option<String> {
    let sql = format!(
        "SELECT data FROM session_message WHERE session_id = ?1 AND type = 'user'
         ORDER BY seq {order}"
    );
    let mut q = c.prepare(&sql).ok()?;
    let mut rows = q.query([id]).ok()?;
    while let Ok(Some(r)) = rows.next() {
        let data: String = r.get(0).ok()?;
        if let Some(t) = user_text(&data).map(|t| sessions::prompt_line(&t)) {
            if !sessions::is_noise(&t) {
                return Some(t);
            }
        }
    }
    None
}

fn is_fallback(title: &str) -> bool {
    FALLBACK_TITLES
        .iter()
        .any(|f| title == *f || title.starts_with(&format!("{f} - ")))
}

pub fn parse(path: &Path) -> Option<Session> {
    let (db, id) = split(path)?;
    let c = open(db)?;
    let (title, cwd, updated): (Option<String>, String, i64) = c
        .query_row(
            "SELECT title, directory, time_updated FROM session_v2
             WHERE id = ?1 AND parent_id IS NULL AND time_archived IS NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()??;
    let size: i64 = c
        .query_row(
            "SELECT COALESCE(SUM(length(data)), 0) FROM session_message WHERE session_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let title = title
        .map(|t| sessions::clean(&t))
        .filter(|t| !t.is_empty() && !is_fallback(t))
        .or_else(|| prompt(&c, id, "ASC").map(sessions::prompt_title))
        .unwrap_or_else(|| "(no prompt)".into());
    Some(Session {
        agent: Agent::OpenCode,
        id: id.to_string(),
        path: path.to_path_buf(),
        dir: cwd.clone(),
        cwd,
        title,
        mtime: time(updated),
        size: size.max(0) as u64,
        last_prompt: prompt(&c, id, "DESC").unwrap_or_default(),
    })
}

/// The last `max` user and assistant messages, oldest first.
pub fn messages(path: &Path, max: usize) -> Vec<Msg> {
    let Some((db, id)) = split(path) else {
        return Vec::new();
    };
    let Some(c) = open(db) else {
        return Vec::new();
    };
    let limit = i64::try_from(max).unwrap_or(-1);
    let rows = c
        .prepare(
            "SELECT type, data FROM session_message
             WHERE session_id = ?1 AND type IN ('user', 'assistant')
             ORDER BY seq DESC LIMIT ?2",
        )
        .and_then(|mut q| {
            q.query_map(rusqlite::params![id, limit], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_default();
    let mut out: Vec<Msg> = rows
        .into_iter()
        .rev()
        .filter_map(|(kind, data)| {
            let user = kind == "user";
            let text = if user {
                user_text(&data)
            } else {
                assistant_text(&data)
            };
            text.map(|text| Msg { user, text })
        })
        .collect();
    let keep = out.len().saturating_sub(max);
    out.split_off(keep)
}

/// The tab title opencode sets for a session: "OC | <title>", cut to 40
/// characters.
pub fn tab_title(title: &str) -> String {
    if title.chars().count() > 40 {
        let cut: String = title.chars().take(37).collect();
        format!("OC | {cut}…")
    } else {
        format!("OC | {title}")
    }
}

/// A made-up opencode database, with only the columns lobby reads.
#[cfg(test)]
pub mod fixture {
    use rusqlite::{params, Connection};
    use std::path::Path;

    pub fn create(db: &Path) -> Connection {
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(db);
        let c = Connection::open(db).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT,
               directory TEXT NOT NULL, title TEXT, time_updated INTEGER NOT NULL,
               time_archived INTEGER);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
               type TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap();
        c
    }

    pub fn session(c: &Connection, id: &str, title: Option<&str>, dir: &str, updated: i64) {
        c.execute(
            "INSERT INTO session_v2 (id, directory, title, time_updated) VALUES (?1, ?2, ?3, ?4)",
            params![id, dir, title, updated],
        )
        .unwrap();
    }

    /// Adds a message: user text, or one assistant text part.
    pub fn message(c: &Connection, session: &str, kind: &str, text: &str) {
        let seq: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM session_message WHERE session_id = ?1",
                [session],
                |r| r.get(0),
            )
            .unwrap();
        let data = if kind == "assistant" {
            serde_json::json!({ "content": [{ "type": "text", "text": text }] })
        } else {
            serde_json::json!({ "text": text })
        };
        c.execute(
            "INSERT INTO session_message (id, session_id, type, seq, data)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                format!("{session}-{seq}"),
                session,
                kind,
                seq,
                data.to_string()
            ],
        )
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_top_level_sessions_with_titles_and_messages() {
        let home = std::env::temp_dir().join(format!("lobby-opencode-{}", std::process::id()));
        let db = crate::paths::opencode_db(&home);
        let c = fixture::create(&db);
        fixture::session(&c, "ses_a", Some("Fix the build"), "/w/api", 2_000);
        fixture::session(
            &c,
            "ses_b",
            Some("New session - 2026-12-01T10:00:00.000Z"),
            "/w/web",
            1_000,
        );
        fixture::session(&c, "ses_old", Some("Old"), "/w/web", 500);
        c.execute(
            "UPDATE session_v2 SET time_archived = 1 WHERE id = 'ses_old'",
            [],
        )
        .unwrap();
        fixture::session(&c, "ses_kid", Some("Child"), "/w/web", 3_000);
        c.execute(
            "UPDATE session_v2 SET parent_id = 'ses_a' WHERE id = 'ses_kid'",
            [],
        )
        .unwrap();
        fixture::message(&c, "ses_a", "user", "why does it fail");
        fixture::message(&c, "ses_a", "assistant", "a missing import");
        fixture::message(&c, "ses_a", "synthetic", "context");
        fixture::message(&c, "ses_a", "user", "<system-reminder>x");
        fixture::message(&c, "ses_a", "user", "fix it\nplease");
        fixture::message(&c, "ses_b", "user", "add a dark   mode");

        let mut found: Vec<_> = scan(&home).into_iter().map(|(p, _, _)| p).collect();
        found.sort();
        assert_eq!(found, [db.join("ses_a"), db.join("ses_b")]);

        let a = parse(&db.join("ses_a")).unwrap();
        assert_eq!(a.agent, Agent::OpenCode);
        assert_eq!((a.id.as_str(), a.cwd.as_str()), ("ses_a", "/w/api"));
        assert_eq!(a.title, "Fix the build");
        assert_eq!(a.last_prompt, "fix it");
        assert_eq!(a.mtime, time(2_000));
        assert!(a.size > 0);
        assert_eq!(a.resume_argv(), ["opencode", "--session", "ses_a"]);

        // An untitled session is named after its first prompt.
        assert_eq!(parse(&db.join("ses_b")).unwrap().title, "add a dark mode");
        assert!(parse(&db.join("ses_old")).is_none());

        let msgs = messages(&db.join("ses_a"), usize::MAX);
        let texts: Vec<_> = msgs.iter().map(|m| (m.user, m.text.as_str())).collect();
        assert_eq!(
            texts,
            [
                (true, "why does it fail"),
                (false, "a missing import"),
                (true, "fix it\nplease"),
            ]
        );
        assert_eq!(messages(&db.join("ses_a"), 1).len(), 1);

        let find = |q: &str| {
            crate::search::search_file(&db.join("ses_a"), Agent::OpenCode, &crate::search::terms(q))
        };
        assert_eq!(find("missing import").unwrap().1, "a missing import");
        assert!(
            find("context").is_none(),
            "synthetic messages are not searched"
        );
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn tab_titles_follow_opencode() {
        assert_eq!(tab_title("Fix the build"), "OC | Fix the build");
        let long = "a".repeat(41);
        assert_eq!(tab_title(&long), format!("OC | {}…", "a".repeat(37)));
    }
}

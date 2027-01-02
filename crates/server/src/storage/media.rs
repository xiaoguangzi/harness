//! SQLite-only indirection. Keep exact base64 strings and JSON key order so
//! restoring a session cannot change model input. Old inline rows still work.
use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) struct Packed {
    pub body: String,
    /// Hash and, when this value carried inline base64, the payload to store.
    /// References that were already markers keep `None`.
    blobs: Vec<(String, Option<String>)>,
}

// Restrict traversal to Harness media fields. Tool arguments, nested JSON
// from the model, and plain text must never be interpreted as references.
fn visit(v: &mut Value, f: &mut impl FnMut(&mut Value) -> Result<()>) -> Result<()> {
    if let Some(rows) = v.as_array_mut() {
        for row in rows {
            visit(row, f)?;
        }
        return Ok(());
    }
    if let Some(items) = v.get_mut("images").and_then(Value::as_array_mut) {
        for part in items {
            media(part, f)?;
        }
    }
    if let Some(items) = v.get_mut("content").and_then(Value::as_array_mut) {
        for part in items {
            if part["type"] == "tool_result" {
                visit(part, f)?;
            } else {
                media(part, f)?;
            }
        }
    }
    Ok(())
}

fn media(part: &mut Value, f: &mut impl FnMut(&mut Value) -> Result<()>) -> Result<()> {
    if matches!(part["type"].as_str(), Some("image" | "document"))
        && part["source"]["type"] == "base64"
        && let Some(data) = part.get_mut("source").and_then(|s| s.get_mut("data"))
    {
        f(data)?;
    }
    Ok(())
}

impl Packed {
    pub fn new(mut v: Value) -> Self {
        let mut blobs = Vec::new();
        visit(&mut v, &mut |data| {
            match data {
                Value::String(s) => {
                    let digest = format!("{:x}", Sha256::digest(s.as_bytes()));
                    let payload = std::mem::take(s);
                    blobs.push((digest.clone(), Some(payload)));
                    *data = json!({"harness_media":digest});
                }
                Value::Object(o) => {
                    if let Some(hash) = o.get("harness_media").and_then(Value::as_str) {
                        blobs.push((hash.to_owned(), None));
                    }
                }
                _ => {}
            }
            Ok(())
        })
        .expect("packing only collects media");
        Self {
            body: v.to_string(),
            blobs,
        }
    }

    fn payloads(&self, db: &Connection, id: &str) -> Result<()> {
        for (hash, data) in &self.blobs {
            if let Some(data) = data {
                db.prepare_cached("INSERT OR IGNORE INTO session_media VALUES(?,?,?)")?
                    .execute(params![id, hash, data])?;
            }
        }
        Ok(())
    }

    // Write after the owner row so an update trigger releases its old links first.
    pub fn link(&self, db: &Connection, id: &str, kind: &str, pos: i64) -> Result<()> {
        self.payloads(db, id)?;
        for (hash, _) in &self.blobs {
            db.prepare_cached("INSERT OR IGNORE INTO session_media_links VALUES(?,?,?,?)")?
                .execute(params![id, kind, pos, hash])?;
        }
        Ok(())
    }

    pub fn link_item(&self, db: &Connection, id: &str, subagent: i64, message: i64) -> Result<()> {
        self.payloads(db, id)?;
        for (hash, _) in &self.blobs {
            db.prepare_cached("INSERT OR IGNORE INTO subagent_message_media VALUES(?,?,?,?)")?
                .execute(params![id, subagent, message, hash])?;
        }
        Ok(())
    }

    /// Links the payloads one transcript entry carries, so a tool output with
    /// an image is released when that entry is replaced or cut.
    pub fn link_transcript_item(
        &self,
        db: &Connection,
        id: &str,
        subagent: i64,
        entry: i64,
    ) -> Result<()> {
        self.payloads(db, id)?;
        for (hash, _) in &self.blobs {
            db.prepare_cached("INSERT OR IGNORE INTO subagent_transcript_media VALUES(?,?,?,?)")?
                .execute(params![id, subagent, entry, hash])?;
        }
        Ok(())
    }
}

fn restore_with(mut v: Value, f: &mut impl FnMut(&str) -> Result<String>) -> Result<Value> {
    visit(&mut v, &mut |data| {
        if let Some(hash) = data["harness_media"].as_str() {
            *data = Value::String(f(hash)?);
        }
        Ok(())
    })?;
    Ok(v)
}

pub(super) fn restore(db: &Connection, id: &str, kind: &str, pos: i64, v: Value) -> Result<Value> {
    restore_with(v, &mut |hash| {
        Ok(db.prepare_cached("SELECT payload FROM session_media JOIN session_media_links USING(session_id,digest)
            WHERE session_id=? AND kind=? AND position=? AND digest=?")?.query_row(params![id,kind,pos,hash],|r| r.get(0))?)
    })
}

pub(super) fn restore_item(
    db: &Connection,
    id: &str,
    subagent: i64,
    message: i64,
    v: Value,
) -> Result<Value> {
    restore_with(v, &mut |hash| {
        Ok(db.prepare_cached("SELECT payload FROM session_media JOIN subagent_message_media USING(session_id,digest)
            WHERE session_id=? AND subagent_position=? AND message_position=? AND digest=?")?
            .query_row(params![id,subagent,message,hash],|r| r.get(0))?)
    })
}

pub(super) fn restore_transcript_item(
    db: &Connection,
    id: &str,
    subagent: i64,
    entry: i64,
    v: Value,
) -> Result<Value> {
    restore_with(v, &mut |hash| {
        Ok(db.prepare_cached("SELECT payload FROM session_media JOIN subagent_transcript_media USING(session_id,digest)
            WHERE session_id=? AND subagent_position=? AND entry_position=? AND digest=?")?
            .query_row(params![id,subagent,entry,hash],|r| r.get(0))?)
    })
}

//! Spotify's internal "collection" service (what the official client uses for Your Library):
//! liked songs/albums ("collection" set), followed artists ("artist"), saved shows ("show").
//! Reading and writing go through the librespot session, so the Web API rate limit doesn't apply.
//! The two small protobuf messages are encoded/decoded by hand.

use anyhow::{Result, anyhow};
use crate::core::Core;

const CT: &str = "application/vnd.collection-v2.spotify.proto";

// ------------------------------------------------------------- protobuf helpers

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
}

fn put_str(out: &mut Vec<u8>, field: u32, s: &str) {
    put_varint(out, ((field << 3) | 2) as u64);
    put_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn put_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    put_varint(out, ((field << 3) | 2) as u64);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn put_u64(out: &mut Vec<u8>, field: u32, v: u64) {
    put_varint(out, (field << 3) as u64);
    put_varint(out, v);
}

fn get_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0;
    while *i < b.len() {
        let byte = b[*i];
        *i += 1;
        v |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    None
}

/// Iterates (field, wire_type, payload) of a message. Varints are returned as their encoding.
fn fields(b: &[u8]) -> Vec<(u32, u8, &[u8])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(key) = get_varint(b, &mut i) else { break };
        let (field, wt) = ((key >> 3) as u32, (key & 7) as u8);
        let start = i;
        match wt {
            0 => {
                if get_varint(b, &mut i).is_none() {
                    break;
                }
            }
            1 => i += 8,
            2 => {
                let Some(len) = get_varint(b, &mut i) else { break };
                let s = i;
                i += len as usize;
                if i > b.len() {
                    break;
                }
                out.push((field, wt, &b[s..i]));
                continue;
            }
            5 => i += 4,
            _ => break,
        }
        if i > b.len() {
            break;
        }
        out.push((field, wt, &b[start..i]));
    }
    out
}

// ------------------------------------------------------------- API

pub struct Item {
    pub uri: String,
    pub added_at: u64,
}

/// Reads a whole set (newest first). Sets: "collection" (tracks + albums), "artist", "show".
pub async fn read_set(core: &Core, set: &str) -> Result<Vec<Item>> {
    let user = core.username().to_string();
    let mut items = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..100 {
        let mut req = Vec::new();
        put_str(&mut req, 1, &user);
        put_str(&mut req, 2, set);
        if let Some(t) = &token {
            put_str(&mut req, 3, t);
        }
        put_u64(&mut req, 4, 300);
        let resp = core
            .request(reqwest::Method::POST, "/collection/v2/paging", Some(CT), Some(CT), Some(req))
            .await
            .map_err(|e| anyhow!("collection {set}: {e}"))?;
        token = None;
        for (f, wt, data) in fields(&resp) {
            match (f, wt) {
                (1, 2) => {
                    let mut uri = String::new();
                    let mut added_at = 0;
                    let mut removed = false;
                    for (ff, fwt, fd) in fields(data) {
                        match (ff, fwt) {
                            (1, 2) => uri = String::from_utf8_lossy(fd).into_owned(),
                            (2, 0) => added_at = get_varint(fd, &mut 0).unwrap_or(0),
                            (3, 0) => removed = get_varint(fd, &mut 0).unwrap_or(0) != 0,
                            _ => {}
                        }
                    }
                    if !uri.is_empty() && !removed {
                        items.push(Item { uri, added_at });
                    }
                }
                (2, 2) if !data.is_empty() => token = Some(String::from_utf8_lossy(data).into_owned()),
                _ => {}
            }
        }
        if token.is_none() {
            break;
        }
    }
    items.sort_by(|a, b| b.added_at.cmp(&a.added_at));
    Ok(items)
}

/// Adds (`add = true`) or removes items of a set, e.g. like a track: ("collection", [track uri]).
pub async fn write_set(core: &Core, set: &str, uris: &[&str], add: bool) -> Result<()> {
    let user = core.username().to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut req = Vec::new();
    put_str(&mut req, 1, &user);
    put_str(&mut req, 2, set);
    for uri in uris {
        let mut item = Vec::new();
        put_str(&mut item, 1, uri);
        put_u64(&mut item, 2, now);
        if !add {
            put_u64(&mut item, 3, 1);
        }
        put_bytes(&mut req, 3, &item);
    }
    put_str(&mut req, 4, &format!("rustify-{now}"));
    core.request(reqwest::Method::POST, "/collection/v2/write", Some(CT), None, Some(req))
        .await
        .map_err(|e| anyhow!("collection write {set}: {e}"))?;
    Ok(())
}

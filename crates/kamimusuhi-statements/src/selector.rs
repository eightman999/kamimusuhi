//! Bounded local candidate ordering. Exchange text for indices only. Never
//! accept evidence bytes, record IDs, or an altered top-k from a selector.
use super::{question, safe};
pub const CHANNEL: &str = "KAMIMUSUHI_FUSION_SELECTOR";
pub const CAPACITY: usize = 32;

pub fn eligible(query: &str) -> bool {
    safe(query) && question(query) && !query.contains(['\n', '`'])
}

#[cfg(unix)]
fn indices(bytes: &[u8], n: usize, k: usize) -> Option<Vec<usize>> {
    let ids: Vec<usize> = serde_json::from_slice(bytes).ok()?;
    let mut seen = [false; CAPACITY];
    if n > CAPACITY
        || ids.len() != k.min(n)
        || ids
            .iter()
            .any(|&i| i >= n || std::mem::replace(&mut seen[i], true))
    {
        return None;
    }
    Some(ids)
}

/// A missing selector, invalid frame or timeout leaves the lexical baseline
/// unchanged. Only the dedicated, local-only individual sets this channel.
#[cfg(unix)]
pub fn order(query: &str, rows: &[&str], limit: usize) -> Option<Vec<usize>> {
    use std::{
        io::{Read, Write},
        net::Shutdown,
        os::unix::net::UnixStream,
        time::Duration,
    };
    let path = std::env::var_os(CHANNEL)?;
    if rows.is_empty()
        || limit == 0
        || rows.len() > CAPACITY
        || !eligible(query)
        || rows.iter().any(|r| !safe(r))
    {
        return None;
    }
    let data = serde_json::to_vec(&(query, rows, limit.min(rows.len()))).ok()?;
    if data.len() > 196608 {
        return None;
    }
    let mut socket = UnixStream::connect(path).ok()?;
    socket
        .set_read_timeout(Some(Duration::from_secs(12)))
        .ok()?;
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    socket.write_all(&data).ok()?;
    socket.shutdown(Shutdown::Write).ok()?;
    let mut out = vec![];
    socket.take(1025).read_to_end(&mut out).ok()?;
    if out.len() > 1024 {
        return None;
    }
    indices(&out, rows.len(), limit)
}

#[cfg(not(unix))]
pub fn order(_: &str, _: &[&str], _: usize) -> Option<Vec<usize>> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn closed_set() {
        assert_eq!(indices(b"[2,1]", 3, 2), Some(vec![2, 1]));
        for bad in [
            b"[1,1]".as_slice(),
            b"[0,4]",
            b"[0]",
            b"[1,0,2]",
            b"[1,true]",
            b"[1,-1]",
            b"{}",
        ] {
            assert_eq!(indices(bad, 3, 2), None);
        }
        for q in [
            "/deep どこ？",
            "今日の予定は散歩。",
            "/review\nfn x(){}",
            "API KEY は何？",
            "user: 誰？",
        ] {
            assert!(!eligible(q));
        }
    }
}

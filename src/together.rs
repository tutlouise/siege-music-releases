//! Listen together: friends hear the same song at the same moment.
//!
//! No setup, no accounts, no server of our own: one person starts a session and gets a
//! link; a friend copies it and Siege Music offers to join. Whoever plays, pauses,
//! seeks or skips, everyone follows.
//!
//! Private: the only thing that ever leaves the PC is a note of what is playing and
//! where - the song (id, title, artist), the next song, the position, playing or
//! paused, and a clock reading - sealed with XChaCha20-Poly1305 under a key that exists
//! only in the link (after the `#`), so the relay that passes it on can't read it.
//! Nothing about you or your PC is in it; a random number tells the members apart.
//!
//! Light: a note is a few hundred bytes, sent only when something changes (play,
//! pause, seek, next song) - nothing while a song just plays. Listening is one idle
//! HTTP connection the relay pings every ~45 s. Each player streams the audio itself,
//! so being in a session costs nothing extra while gaming.
//!
//! The relay is ntfy.sh (a free public message relay): `POST /<topic>` to send,
//! `GET /<topic>/json` to listen. The topic is 128 random bits, also from the link.
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};

use crate::yt::Track;

const RELAY: &str = "https://ntfy.sh";
const SCHEME: &str = "siege-music://listen/";

#[derive(Clone, PartialEq, Eq)]
pub struct Room {
    pub topic: String,
    key: [u8; 32],
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Room({})", self.topic) // never print the key
    }
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the system's random numbers");
    b
}

impl Room {
    pub fn new() -> Room {
        Room { topic: format!("sm-{}", B64.encode(random::<16>())), key: random() }
    }

    /// What you send your friends.
    pub fn link(&self) -> String {
        format!("{SCHEME}{}#{}", self.topic, B64.encode(self.key))
    }

    /// Find a session link anywhere in `text` (a pasted message, the clipboard).
    pub fn parse(text: &str) -> Option<Room> {
        let rest = &text[text.find(SCHEME)? + SCHEME.len()..];
        let (topic, rest) = rest.split_once('#')?;
        let key: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
        let ok = topic.len() <= 64 && topic.starts_with("sm-") && topic.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let key: [u8; 32] = B64.decode(key).ok()?.try_into().ok()?;
        ok.then(|| Room { topic: topic.to_string(), key })
    }

    fn seal(&self, plain: &[u8]) -> String {
        let nonce = random::<24>();
        let c = XChaCha20Poly1305::new((&self.key).into()).encrypt(XNonce::from_slice(&nonce), plain).expect("sealing never fails");
        let mut out = nonce.to_vec();
        out.extend_from_slice(&c);
        B64.encode(out)
    }

    /// None: not from this session (wrong key, tampered, or junk on the topic).
    fn open(&self, msg: &str) -> Option<Vec<u8>> {
        let b = B64.decode(msg.trim()).ok()?;
        if b.len() < 24 + 16 {
            return None;
        }
        let (nonce, c) = b.split_at(24);
        XChaCha20Poly1305::new((&self.key).into()).decrypt(XNonce::from_slice(nonce), c).ok()
    }
}

/// What members tell each other.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// The sender (a random number per session).
    pub f: u64,
    /// The sender's clock, Unix ms, when `pos` was read.
    pub t: u64,
    /// "I just joined": whoever started the session answers with where it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hi: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<Track>,
    /// What plays after it, so every player lines up the same song.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Track>,
    #[serde(default)]
    pub pos: f64,
    #[serde(default)]
    pub playing: bool,
}

pub fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A note as it arrived.
#[derive(Debug)]
pub struct Heard {
    pub note: Note,
    /// The relay's clock when it took the note (Unix seconds).
    pub relay_s: u64,
    /// Our clock minus the relay's, ms (whole seconds: the relay counts in seconds).
    pub skew_ms: i64,
    /// Arrived live (not a catch-up of something said before we connected).
    pub live: bool,
}

impl Heard {
    /// Where the song is now, by our clock. Clocks are usually within a few ms of each
    /// other (Windows sets them from the internet); if the sender's or ours is off by
    /// more than a few seconds, the relay's clock is used instead (to ~1 s).
    pub fn pos_now(&self, now_ms: u64) -> f64 {
        let n = &self.note;
        if !n.playing {
            return n.pos;
        }
        let relay_ms = self.relay_s as i64 * 1000;
        let ours_ok = self.skew_ms.abs() < 2500;
        let sender_ok = (n.t as i64 - relay_ms).abs() < 3500;
        let now = now_ms as i64 - if ours_ok { 0 } else { self.skew_ms };
        let sent = if sender_ok { n.t as i64 } else { relay_ms + 500 };
        n.pos + ((now - sent).max(0) as f64 / 1000.0)
    }
}

/// Send a note (sealed).
pub async fn say(client: &reqwest::Client, room: &Room, note: &Note) -> Result<(), String> {
    let body = room.seal(&serde_json::to_vec(note).map_err(|e| e.to_string())?);
    client
        .post(format!("{RELAY}/{}", room.topic))
        .body(body)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map(|_| ())
        .map_err(|e| format!("couldn't reach the relay: {e}"))
}

#[derive(Deserialize)]
struct Event {
    #[serde(default)]
    id: String,
    #[serde(default)]
    time: u64,
    event: String,
    #[serde(default)]
    message: String,
}

/// Listen until dropped (the task is aborted on leave). Reconnects by itself, picking
/// up what was said meanwhile. `up(true/false)`: connected / lost.
pub async fn listen(client: reqwest::Client, room: Room, heard: impl Fn(Heard), up: impl Fn(bool)) {
    // first connect: everything the relay still holds (the latest note says where the
    // session is); later: only what came after the last note we saw
    let mut since = "all".to_string();
    let mut fails = 0u32;
    loop {
        // (this request stays open: it replaces the client's 20 s timeout with a day;
        // a dead line is noticed by the 100 s silence check below)
        let got = client
            .get(format!("{RELAY}/{}/json?since={since}", room.topic))
            .timeout(Duration::from_secs(86_400))
            .send()
            .await
            .and_then(|r| r.error_for_status());
        if let Ok(mut r) = got {
            let mut buf: Vec<u8> = Vec::new();
            let (mut skew_ms, mut open_s) = (0i64, u64::MAX);
            // what was said before we connected: only the newest note matters (where the
            // session is now); it's handed over once the catch-up stops coming
            let mut caught_up: Option<Heard> = None;
            loop {
                // the relay pings every ~45 s: silence for 100 s means the line is dead
                let wait = if caught_up.is_some() { Duration::from_millis(250) } else { Duration::from_secs(100) };
                let chunk = match tokio::time::timeout(wait, r.chunk()).await {
                    Ok(Ok(Some(c))) => c,
                    Err(_) if caught_up.is_some() => {
                        heard(caught_up.take().unwrap());
                        continue;
                    }
                    _ => break,
                };
                buf.extend_from_slice(&chunk);
                while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=nl).collect();
                    let Ok(e) = serde_json::from_slice::<Event>(&line) else { continue };
                    match e.event.as_str() {
                        "open" => {
                            fails = 0;
                            open_s = e.time;
                            skew_ms = (unix_ms() / 1000) as i64 * 1000 - e.time as i64 * 1000;
                            up(true);
                        }
                        "message" => {
                            since = e.id.clone();
                            let Some(note) = room.open(&e.message).and_then(|p| serde_json::from_slice::<Note>(&p).ok()) else { continue };
                            let h = Heard { note, relay_s: e.time, skew_ms, live: e.time + 2 >= open_s };
                            if h.live {
                                if let Some(c) = caught_up.take() {
                                    heard(c);
                                }
                                heard(h);
                            } else if !h.note.hi {
                                caught_up = Some(h); // (old hellos: nobody's waiting for an answer)
                            }
                        }
                        _ => {} // keepalive
                    }
                }
                if buf.len() > 64 << 10 {
                    buf.clear(); // not the relay talking: don't grow
                }
            }
        }
        up(false);
        fails += 1;
        tokio::time::sleep(Duration::from_secs((2u64 << fails.min(5)).min(60))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_round_trips_and_is_found_in_a_message() {
        let r = Room::new();
        let msg = format!("yo join me {} !!", r.link());
        assert_eq!(Room::parse(&msg), Some(r.clone()));
        assert!(Room::parse("siege-music://listen/sm-abc#short").is_none());
        assert!(Room::parse("nothing here").is_none());
        assert!(!format!("{r:?}").contains(&B64.encode(r.key)), "the key never shows in logs");
    }

    #[test]
    fn only_the_key_holder_can_read_and_tampering_is_caught() {
        let (a, b) = (Room::new(), Room::new());
        let s = a.seal(b"hello");
        assert_eq!(a.open(&s).as_deref(), Some(&b"hello"[..]));
        assert!(b.open(&s).is_none());
        let mut raw = B64.decode(&s).unwrap();
        *raw.last_mut().unwrap() ^= 1;
        assert!(a.open(&B64.encode(raw)).is_none());
        assert_ne!(a.seal(b"hello"), s, "a fresh nonce every time");
    }

    #[test]
    fn position_now_from_the_note() {
        let note = Note { f: 1, t: 1_000_000, hi: false, now: None, next: None, pos: 30.0, playing: true };
        let h = Heard { note: note.clone(), relay_s: 1000, skew_ms: 0, live: true };
        assert!((h.pos_now(1_002_000) - 32.0).abs() < 1e-9, "2 s later: 2 s further");
        // the sender's clock is a minute fast: go by the relay's (+0.5 s)
        let h = Heard { note: Note { t: 1_060_000, ..note.clone() }, relay_s: 1000, skew_ms: 0, live: true };
        assert!((h.pos_now(1_002_000) - 31.5).abs() < 1e-9);
        // our clock is 10 s fast
        let h = Heard { note: note.clone(), relay_s: 1000, skew_ms: 10_000, live: true };
        assert!((h.pos_now(1_012_000) - 32.0).abs() < 1e-9);
        // paused: stays put
        let h = Heard { note: Note { playing: false, ..note }, relay_s: 1000, skew_ms: 0, live: true };
        assert_eq!(h.pos_now(9_999_999), 30.0);
    }

    #[test]
    fn a_note_is_small() {
        let t = Track { id: "dQw4w9WgXcQ".into(), title: "A fairly long song title (Remastered 2011)".into(), artist: "Someone & Someone Else".into(), album: "An Album".into(), secs: Some(213), artist_id: Some("UCxxxxxxxxxxxxxxxxxxxxxx".into()), album_id: Some("MPREb_xxxxxxxxxxx".into()) };
        let n = Note { f: u64::MAX, t: unix_ms(), hi: false, now: Some(t.clone()), next: Some(t), pos: 123.456, playing: true };
        let sealed = Room::new().seal(&serde_json::to_vec(&n).unwrap());
        assert!(sealed.len() < 1200, "{} bytes", sealed.len());
    }
}

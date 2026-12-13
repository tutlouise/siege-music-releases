//! A song's lyrics, timed to the song where possible.
//!
//! Where they come from, best first (see `find`):
//! 1. LRCLIB (lrclib.net): an open database of synced lyrics. No key and no sign-in.
//!    First an exact lookup by title, artist, album and length, then a search whose
//!    results are scored here (`best`), because it holds many copies of one song, cut
//!    from different releases of different lengths.
//! 2. YouTube Music's own Lyrics tab (Musixmatch or LyricFind, through rustypipe):
//!    licensed and tidy, but plain text with no timing.
//!
//! Spotify's lyrics need a signed-in Spotify account and Musixmatch's API needs a key
//! (its free tier shows 30% of a song), so neither is used. Captions on the music video
//! are timed to the video, not the song (intros and skits), and often written in
//! capitals between ♪ marks, so they are not used either.
use rustypipe::client::RustyPipe;
use serde::Deserialize;

use crate::yt::Track;

const GET: &str = "https://lrclib.net/api/get";
const SEARCH: &str = "https://lrclib.net/api/search";
/// A search result further than this from the song's length (seconds) is another cut.
const MAX_GAP: f64 = 8.0;

/// One line of lyrics. `at` is when it starts (seconds into the song), when timed.
/// An empty `text` is a gap: an instrumental break when timed, a verse break when not.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub at: Option<f64>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Lyrics {
    pub lines: Vec<Line>,
    /// every line has a time
    pub synced: bool,
    /// a song with no words (`lines` is empty)
    pub instrumental: bool,
    /// where they came from, for the credit line under them
    pub source: String,
}

impl Lyrics {
    /// The line being sung at song second `t`: the last line that starts at or before
    /// it. None before the first line, and for untimed lyrics.
    pub fn line_at(&self, t: f64) -> Option<usize> {
        if !self.synced {
            return None;
        }
        self.lines.partition_point(|l| l.at.is_some_and(|a| a <= t)).checked_sub(1)
    }
}

/// The song's lyrics, or None when no source has them (or none can be reached).
pub async fn find(http: &reqwest::Client, rp: &RustyPipe, t: &Track) -> Option<Lyrics> {
    let mut plain = None;
    if let Some(l) = lrclib(http, t).await {
        if l.synced || l.instrumental {
            return Some(l);
        }
        plain = Some(l);
    }
    // YouTube Music's text is licensed and checked: better than a plain LRCLIB copy
    ytm_tab(rp, &t.id).await.or(plain)
}

fn user_agent() -> String {
    // LRCLIB asks clients to say who they are
    format!("Siege Music {} (https://github.com/tutlouise/siege-music-releases)", crate::update::VERSION)
}

/// An LRCLIB record (only the fields used here).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Rec {
    track_name: String,
    artist_name: String,
    duration: Option<f64>,
    instrumental: bool,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

impl Rec {
    fn lyrics(&self) -> Option<Lyrics> {
        let source = "LRCLIB".to_string();
        if let Some(lines) = self.synced_lyrics.as_deref().map(parse_lrc).filter(|v| !v.is_empty()) {
            return Some(Lyrics { lines, synced: true, instrumental: false, source });
        }
        if let Some(p) = self.plain_lyrics.as_deref().filter(|p| !p.trim().is_empty()) {
            return Some(Lyrics { lines: plain_lines(p), synced: false, instrumental: false, source });
        }
        self.instrumental.then(|| Lyrics { lines: Vec::new(), synced: false, instrumental: true, source })
    }
}

async fn lrclib(http: &reqwest::Client, t: &Track) -> Option<Lyrics> {
    let ua = user_agent();
    let artist = t.artist.split(", ").next().unwrap_or(&t.artist);
    // 1. the exact signature (LRCLIB allows 2 s either side on the length)
    if let Some(secs) = t.secs {
        let secs = secs.to_string();
        let url = reqwest::Url::parse_with_params(GET, &[("track_name", t.title.as_str()), ("artist_name", artist), ("album_name", t.album.as_str()), ("duration", &secs)]).ok()?;
        if let Ok(r) = http.get(url).header(reqwest::header::USER_AGENT, &ua).send().await
            && r.status().is_success()
            && let Some(l) = r.json::<Rec>().await.ok().and_then(|r| r.lyrics())
        {
            return Some(l);
        }
    }
    // 2. a search: by fields, then (an artist with a comma in its name, a title in
    // another form) by free text
    let title = clean_title(&t.title);
    let full = format!("{title} {}", t.artist);
    let tries: [&[(&str, &str)]; 2] = [&[("track_name", &title), ("artist_name", artist)], &[("q", &full)]];
    for params in tries {
        let url = reqwest::Url::parse_with_params(SEARCH, params).ok()?;
        let Ok(r) = http.get(url).header(reqwest::header::USER_AGENT, &ua).send().await else { return None };
        let recs: Vec<Rec> = r.json().await.unwrap_or_default();
        if let Some(l) = best(&recs, t).and_then(Rec::lyrics) {
            return Some(l);
        }
    }
    None
}

/// The search result most likely to be this song: the same title and artist, the
/// closest length, timed over untimed. None when nothing is close enough.
fn best<'a>(recs: &'a [Rec], t: &Track) -> Option<&'a Rec> {
    let want = norm(&clean_title(&t.title));
    let artists: Vec<String> = t.artist.split([',', '&']).map(norm).filter(|a| !a.is_empty()).collect();
    let score = |r: &Rec| -> Option<f64> {
        let gap = match (r.duration, t.secs) {
            (Some(d), Some(s)) => (d - f64::from(s)).abs(),
            _ => MAX_GAP / 2.0, // unknown: allowed, but behind any close one
        };
        if gap > MAX_GAP {
            return None;
        }
        let title = similar(&want, &norm(&clean_title(&r.track_name)));
        let their = norm(&r.artist_name);
        let artist = artists.iter().any(|a| their.contains(a.as_str()) || a.contains(their.as_str()));
        // an artist written another way (in another script) passes only on a near-exact length
        if title < 0.6 || !(artist || (title == 1.0 && gap <= 2.0)) {
            return None;
        }
        let has = r.synced_lyrics.is_some() as u8 as f64 * 1.5 + r.plain_lyrics.is_some() as u8 as f64 * 0.5;
        Some(title * 2.0 + artist as u8 as f64 + has - gap / 4.0)
    };
    recs.iter().filter_map(|r| Some((score(r)?, r))).max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, r)| r)
}

/// YouTube Music's Lyrics tab: two requests (the song's details hold the lyrics id).
async fn ytm_tab(rp: &RustyPipe, id: &str) -> Option<Lyrics> {
    let qy = rp.query();
    let lid = qy.music_details(id).await.ok()?.lyrics_id?;
    let l = qy.music_lyrics(&lid).await.ok()?;
    if l.body.trim().is_empty() {
        return None;
    }
    // the footer reads "Source: Musixmatch"
    let by = l.footer.trim().strip_prefix("Source:").map(str::trim).filter(|s| !s.is_empty());
    let source = by.map_or("YouTube Music".into(), |b| format!("YouTube Music ({b})"));
    Some(Lyrics { lines: plain_lines(&l.body), synced: false, instrumental: false, source })
}

fn plain_lines(s: &str) -> Vec<Line> {
    let v: Vec<Line> = s.lines().map(|l| Line { at: None, text: l.trim().to_string() }).collect();
    let start = v.iter().position(|l| !l.text.is_empty()).unwrap_or(v.len());
    let end = v.iter().rposition(|l| !l.text.is_empty()).map_or(start, |i| i + 1);
    v[start..end].to_vec()
}

/// "mm:ss", "mm:ss.xx" or "mm:ss:xx" in seconds.
fn lrc_time(tag: &str) -> Option<f64> {
    let (m, s) = tag.split_once(':')?;
    if m.is_empty() || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let s = s.replacen(':', ".", 1);
    if !s.bytes().next()?.is_ascii_digit() || !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    Some(m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?)
}

/// An LRC file's timed lines, in time order. A line may carry several times (a
/// chorus written once); `[offset:ms]` moves every line; metadata tags (`[ar:...]`) and
/// word times (`<mm:ss.xx>`, "enhanced" LRC) are dropped.
pub fn parse_lrc(s: &str) -> Vec<Line> {
    let mut offset = 0.0;
    let mut out = Vec::new();
    for raw in s.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(r) = rest.strip_prefix('[') {
            let Some(end) = r.find(']') else { break };
            let tag = r[..end].trim();
            if let Some(t) = lrc_time(tag) {
                times.push(t);
            } else if let Some(ms) = tag.strip_prefix("offset:") {
                offset = ms.trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
            }
            rest = &r[end + 1..];
        }
        let text = drop_word_times(rest).split_whitespace().collect::<Vec<_>>().join(" ");
        out.extend(times.into_iter().map(|t| Line { at: Some(t), text: text.clone() }));
    }
    // a positive offset shows the words sooner
    for l in &mut out {
        l.at = l.at.map(|a| (a - offset).max(0.0));
    }
    out.sort_by(|a, b| a.at.unwrap_or(0.0).total_cmp(&b.at.unwrap_or(0.0)));
    out
}

fn drop_word_times(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        match rest[i + 1..].find('>') {
            Some(j) if lrc_time(&rest[i + 1..i + 1 + j]).is_some() => rest = &rest[i + j + 2..],
            _ => {
                out.push('<');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A title without the parts releases differ by: "(feat. X)", "- Remastered 2011",
/// "[Radio Edit]". A remix, a live take or an acoustic version keeps its name: their
/// words or timing differ.
fn clean_title(t: &str) -> String {
    // what the part starts with ("(2011 Remaster)" counts too)
    const DROP: [&str; 13] =
        ["feat", "ft.", "with ", "remaster", "single version", "album version", "radio edit", "explicit", "clean", "mono", "stereo", "from ", "official"];
    let drops = |s: &str| {
        let s = s.trim().to_lowercase();
        DROP.iter().any(|d| s.starts_with(d)) || s.contains("remaster")
    };
    let mut out = String::new();
    let mut rest = t;
    // bracketed parts
    while let Some(i) = rest.find(['(', '[']) {
        let close = if rest.as_bytes()[i] == b'(' { ')' } else { ']' };
        let Some(j) = rest[i..].find(close) else { break };
        out.push_str(&rest[..i]);
        let inner = &rest[i + 1..i + j];
        if !drops(inner) {
            out.push_str(&rest[i..=i + j]);
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    // a " - Remastered 2011" tail
    if let Some(i) = out.rfind(" - ")
        && drops(&out[i + 3..])
    {
        out.truncate(i);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lowercase letters and digits, words split by single spaces ("&" is "and").
fn norm(s: &str) -> String {
    let s = s.to_lowercase().replace('&', " and ");
    let kept: String = s.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 1 for the same words, else the share of words in common (0 to 1).
fn similar(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let wa: std::collections::HashSet<&str> = a.split(' ').collect();
    let wb: std::collections::HashSet<&str> = b.split(' ').collect();
    let union = wa.union(&wb).count();
    if union == 0 { 0.0 } else { wa.intersection(&wb).count() as f64 / union as f64 }
}

/// `siege-music --lyrics <song> [--at <secs>]`: finds a song on YouTube Music and
/// prints its lyrics, or the line sung at `secs`.
pub fn cli(args: &[String]) -> i32 {
    let at = args.iter().position(|a| a == "--at").and_then(|i| args.get(i + 1)?.parse::<f64>().ok());
    let words: Vec<&str> = args[1..].iter().map(String::as_str).take_while(|a| *a != "--at").collect();
    if words.is_empty() {
        eprintln!("usage: siege-music --lyrics <song> [--at <secs>]");
        return 2;
    }
    let q = words.join(" ");
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return 1 };
    rt.block_on(async {
        let yt = crate::yt::Yt::new();
        let t = match yt.search(&q).await {
            Ok((v, _)) if !v.is_empty() => v[0].clone(),
            Ok(_) => {
                eprintln!("No song found for \"{q}\".");
                return 1;
            }
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        };
        println!("{} - {} ({} s)", t.artist, t.title, t.secs.unwrap_or(0));
        let rp = RustyPipe::builder().storage_dir(std::env::temp_dir().join("siege-music")).build().unwrap_or_else(|_| RustyPipe::new());
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).build().unwrap_or_default();
        let started = std::time::Instant::now();
        let Some(l) = find(&http, &rp, &t).await else {
            println!("No lyrics found.");
            return 1;
        };
        let kind = if l.instrumental { "instrumental" } else if l.synced { "synced" } else { "plain" };
        println!("{kind}, {} lines, from {} ({} ms)\n", l.lines.len(), l.source, started.elapsed().as_millis());
        let show = |l: &Line| match l.at {
            Some(a) => format!("[{:02}:{:05.2}] {}", (a / 60.0) as u32, a % 60.0, l.text),
            None => l.text.clone(),
        };
        match at {
            Some(s) => match l.line_at(s) {
                Some(i) => println!("at {s} s: {}", show(&l.lines[i])),
                None if l.synced => println!("at {s} s: (before the first line)"),
                None => println!("these lyrics are not timed"),
            },
            None => l.lines.iter().for_each(|x| println!("{}", show(x))),
        }
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(title: &str, artist: &str, secs: u32) -> Track {
        Track { id: String::new(), title: title.into(), artist: artist.into(), album: String::new(), secs: Some(secs), artist_id: None, album_id: None }
    }

    fn rec(title: &str, artist: &str, secs: f64, synced: bool) -> Rec {
        Rec {
            track_name: title.into(),
            artist_name: artist.into(),
            duration: Some(secs),
            synced_lyrics: synced.then(|| "[00:01.00]la".into()),
            plain_lyrics: Some("la".into()),
            ..Rec::default()
        }
    }

    #[test]
    fn lrc_lines() {
        let l = parse_lrc("[ar:Someone]\n[ti:Song]\n[00:12.50]First line \n[01:02.00][00:30.25]Chorus\n[02:00.00]\n[00:05:10]Early");
        let got: Vec<(f64, &str)> = l.iter().map(|x| (x.at.unwrap(), x.text.as_str())).collect();
        assert_eq!(got, vec![(5.10, "Early"), (12.5, "First line"), (30.25, "Chorus"), (62.0, "Chorus"), (120.0, "")]);
    }

    #[test]
    fn lrc_offset_and_word_times() {
        let l = parse_lrc("[offset:+500]\n[00:10.00]<00:10.00>Hello <00:10.60>there <b>");
        assert_eq!(l, vec![Line { at: Some(9.5), text: "Hello there <b>".into() }]);
    }

    #[test]
    fn line_at_time() {
        let l = Lyrics { lines: parse_lrc("[00:10.00]a\n[00:20.00]b\n[00:30.00]c"), synced: true, instrumental: false, source: String::new() };
        assert_eq!(l.line_at(5.0), None);
        assert_eq!(l.line_at(10.0), Some(0));
        assert_eq!(l.line_at(25.0), Some(1));
        assert_eq!(l.line_at(999.0), Some(2));
        let plain = Lyrics { synced: false, ..l };
        assert_eq!(plain.line_at(25.0), None);
    }

    #[test]
    fn titles_cleaned() {
        assert_eq!(clean_title("Hey Jude - Remastered 2015"), "Hey Jude");
        assert_eq!(clean_title("Stay (feat. Justin Bieber)"), "Stay");
        assert_eq!(clean_title("Song [Radio Edit] (with Someone)"), "Song");
        assert_eq!(clean_title("Song (Acoustic)"), "Song (Acoustic)");
        assert_eq!(clean_title("Song - Live at Wembley"), "Song - Live at Wembley");
        assert_eq!(clean_title("Weird (unclosed"), "Weird (unclosed");
    }

    #[test]
    fn best_takes_the_same_cut() {
        let t = track("STAY", "The Kid LAROI, Justin Bieber", 142);
        let recs = vec![
            rec("STAY (Official Video)", "The Kid LAROI, Justin Bieber", 158.0, true), // the video's cut
            rec("STAY", "The Kid LAROI", 140.0, false),
            rec("STAY", "The Kid LAROI.", 142.0, true),
            rec("Stay", "Rihanna", 142.0, true), // another song
        ];
        assert_eq!(best(&recs, &t).map(|r| (r.artist_name.as_str(), r.duration)), Some(("The Kid LAROI.", Some(142.0))));
    }

    #[test]
    fn best_refuses_strangers() {
        let t = track("Dynamite", "BTS", 199);
        assert!(best(&[rec("Dynamite", "Taio Cruz", 203.0, true)], &t).is_none(), "another artist");
        assert!(best(&[rec("Dynamite", "BTS", 230.0, true)], &t).is_none(), "another cut");
        // the artist in another script: only on an exact title and a near-exact length
        assert!(best(&[rec("Dynamite", "방탄소년단", 199.0, true)], &t).is_some());
        assert!(best(&[rec("Dynamite", "방탄소년단", 205.0, true)], &t).is_none());
    }

    #[test]
    fn plain_text_trimmed() {
        let v = plain_lines("\n\nOne\n\nTwo  \n\n");
        assert_eq!(v.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), vec!["One", "", "Two"]);
    }
}

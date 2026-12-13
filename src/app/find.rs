//! Offline matches in the user's collection. No network search or suggestions.
use super::*;

fn normalized(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' => out.push('a'),
            'é' | 'è' | 'ê' | 'ë' | 'ē' => out.push('e'),
            'í' | 'ì' | 'î' | 'ï' | 'ī' => out.push('i'),
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' => out.push('o'),
            'ú' | 'ù' | 'û' | 'ü' | 'ū' => out.push('u'),
            'ç' | 'č' => out.push('c'),
            'ý' | 'ÿ' => out.push('y'),
            'ñ' => out.push('n'),
            'š' => out.push('s'),
            'ž' => out.push('z'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            '\'' | '’' | '\u{300}'..='\u{36f}' => {}
            c if c.is_alphanumeric() => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

pub(super) struct Filter {
    words: Vec<String>,
}

impl Filter {
    pub(super) fn new(query: &str) -> Self {
        Self { words: normalized(query).split_whitespace().map(str::to_owned).collect() }
    }

    pub(super) fn matches(&self, t: &Track, source: &str) -> bool {
        if self.words.is_empty() {
            return true;
        }
        let fields = normalized(&format!("{} {} {}", t.title, t.artist, t.album));
        self.words.iter().all(|word| fields.contains(word.as_str()) || source.contains(word.as_str()))
    }
}

fn local_results(lib: &Library, downloads: &[Track], history: &[Track], query: &str) -> Vec<Track> {
    let filter = Filter::new(query);
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    let mut collect = |tracks: &[Track], name: &str| {
        let source = normalized(name);
        for t in tracks {
            if !seen.contains(&t.id) && filter.matches(t, &source) {
                seen.insert(t.id.clone());
                hits.push(t.clone());
            }
        }
    };
    collect(&lib.liked, "Liked songs");
    for p in &lib.playlists {
        collect(&p.tracks, &p.name);
    }
    collect(downloads, "Downloads");
    collect(history, "History");
    hits
}

/// Reuse an immutable list while the user scrolls. Downloads can also
/// change on disk when the user manages the files in Explorer.
pub(super) struct Collection {
    src: Src,
    tracks: Arc<Vec<Track>>,
    bytes: u64,
    checked: Instant,
}

impl App {
    pub(super) fn collection(&mut self, src: Src) -> (Arc<Vec<Track>>, u64) {
        if let Some(c) = &self.collection
            && c.src == src
            && (src != Src::Downloads || c.checked.elapsed() < Duration::from_secs(3))
        {
            return (c.tracks.clone(), c.bytes);
        }
        self.filtered_rows = None;
        let tracks = Arc::new(self.list(&src));
        let bytes = if src == Src::Downloads {
            tracks.iter().filter_map(|t| self.dl.songs.get(&t.id)).map(|e| e.bytes).fold(0, u64::saturating_add)
        } else {
            0
        };
        self.collection = Some(Collection { src, tracks: tracks.clone(), bytes, checked: Instant::now() });
        (tracks, bytes)
    }

    pub(super) fn invalidate_library(&mut self) {
        self.collection = None;
        self.filtered_rows = None;
        self.searched.remove(&Tab::Library);
    }

    pub(super) fn find_local(&mut self) {
        let q = self.query.trim();
        if self.searched.get(&Tab::Library).is_some_and(|prev| prev == q) {
            return;
        }
        self.local_hits = local_results(&self.lib, &self.dl.tracks(), &self.set.history, q);
        self.searched.insert(Tab::Library, q.to_owned());
    }

    pub(super) fn open_library_search(&mut self) {
        self.tab = Tab::Library;
        self.query.clear();
        self.suggest_open = false;
        self.typed_at = None;
        self.focus_search = true;
        self.go(View::Search);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, name: &str) -> Track {
        Track { id: id.into(), title: name.into(), artist: "Björk".into(), album: "Live".into(), secs: None, artist_id: None, album_id: None }
    }

    #[test]
    fn words_cross_fields_and_playlist_names_without_duplicates() {
        let mut lib = Library::default();
        let t = track("a", "Café d’été");
        lib.liked.push(t.clone());
        lib.create_with("Road trip", vec![t.clone(), track("b", "Sky")]);
        let history = [t.clone(), track("c", "Cosmos")];
        assert_eq!(local_results(&lib, &[], &history, "trip BJORK caFE"), vec![t.clone()]);
        assert_eq!(local_results(&lib, &[], &history, "d'ete live"), vec![t]);
        assert_eq!(local_results(&lib, &[], &history, "bjork").len(), 3);
        assert_eq!(local_results(&lib, &history, &[], "downloads cosmos").len(), 1);
        assert!(local_results(&lib, &[], &history, "road cosmos").is_empty());
        assert!(Filter::new("天空").matches(&track("d", "天空"), ""));
    }
}

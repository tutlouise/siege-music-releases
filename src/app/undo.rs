//! One-step recovery for removals. A new message replaces the old action.
use super::*;
use crate::library::Playlist;

pub(super) enum Undo {
    Playlist(usize, Playlist),
    History(Vec<Track>),
    Removed {
        src: Src,
        at: usize,
        track: Track,
        automatic: bool,
    },
    Manual(VecDeque<Track>),
    Upcoming {
        manual: VecDeque<Track>,
        songs: VecDeque<Track>,
        automatic: std::collections::BTreeSet<String>,
        context: Vec<Track>,
        order: Option<Vec<String>>,
        autoplay: bool,
        resume_next: bool,
    },
}

impl App {
    pub(super) fn offer_undo(&mut self, message: impl Into<String>, action: Undo) {
        self.say(message);
        self.undo = Some(Box::new(action));
    }

    pub(super) fn clear_queue(&mut self, all: bool) {
        let manual = std::mem::take(&mut self.user_q);
        if all {
            let action = Undo::Upcoming {
                manual,
                songs: std::mem::take(&mut self.up_next),
                automatic: std::mem::take(&mut self.set.autoplay_ids),
                context: std::mem::take(&mut self.context),
                order: self.unshuffled.take(),
                autoplay: self.set.autoplay,
                resume_next: std::mem::take(&mut self.set.resume_next),
            };
            self.mix_wait = None;
            self.set_autoplay(false);
            self.offer_undo("Queue cleared · Autoplay off", action);
        } else {
            self.offer_undo("Queued songs removed", Undo::Manual(manual));
        }
        self.drop_preload();
        self.dirty();
    }

    pub(super) fn forget_queue_undo(&mut self) {
        if matches!(
            self.undo.as_deref(),
            Some(Undo::Upcoming { .. } | Undo::Manual(_) | Undo::Removed { src: Src::UpNext | Src::UserQueue, .. })
        ) {
            self.status = None;
            self.undo = None;
        }
    }

    pub(super) fn undo_last(&mut self) {
        let Some(action) = self.undo.take() else { return };
        self.status = None;
        match *action {
            Undo::Playlist(i, p) => {
                let i = i.min(self.lib.playlists.len());
                self.lib.playlists.insert(i, p);
                self.back.retain(|v| !matches!(v, View::Playlist(_)));
                self.save_lib();
                self.go(View::Playlist(i));
            }
            Undo::History(old) => {
                let mut seen: HashSet<_> = self.set.history.iter().map(|t| t.id.clone()).collect();
                self.set.history.extend(old.into_iter().filter(|t| seen.insert(t.id.clone())));
                self.set.history.truncate(60);
                self.invalidate_library();
            }
            Undo::Manual(q) => {
                self.user_q = q;
                self.drop_preload();
            }
            Undo::Upcoming { manual, songs, automatic, context, order, autoplay, resume_next } => {
                self.user_q = manual;
                self.up_next = songs;
                self.set.autoplay_ids = automatic;
                self.context = context;
                self.unshuffled = order;
                self.set.resume_next = resume_next;
                self.drop_preload();
                self.set_autoplay(autoplay);
            }
            Undo::Removed { src, at, track, automatic } => match src {
                Src::UserQueue => {
                    self.user_q.insert(at.min(self.user_q.len()), track);
                    self.drop_preload();
                }
                Src::UpNext => {
                    if automatic {
                        self.set.autoplay_ids.insert(track.id.clone());
                    }
                    self.up_next.insert(at.min(self.up_next.len()), track);
                    self.drop_preload();
                }
                Src::Playlist(i) => {
                    if let Some(p) = self.lib.playlists.get_mut(i)
                        && !p.tracks.iter().any(|t| t.id == track.id)
                    {
                        p.tracks.insert(at.min(p.tracks.len()), track);
                        self.save_lib();
                    }
                }
                Src::Recent => {
                    if !self.set.history.iter().any(|t| t.id == track.id) {
                        self.set.history.insert(at.min(self.set.history.len()), track);
                        self.set.history.truncate(60);
                        self.invalidate_library();
                    }
                }
                Src::Liked => {
                    if !self.lib.is_liked(&track.id) {
                        self.lib.liked.insert(at.min(self.lib.liked.len()), track);
                        self.save_lib();
                    }
                }
                _ => {}
            },
        }
        self.dirty();
    }
}

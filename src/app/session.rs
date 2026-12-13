//! Session state shared by the full player, mini player and media controls.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SleepTimer {
    #[default]
    Off,
    EndOfSong,
    Until(Instant),
}

/// Reorder surviving entries only. Keep extra occurrences and songs added
/// after Shuffle was turned on, in their relative order at the end.
pub(super) fn restore_order(q: &mut VecDeque<Track>, original: &[String]) {
    let mut positions: HashMap<&str, VecDeque<usize>> = HashMap::new();
    for (i, id) in original.iter().enumerate() {
        positions.entry(id).or_default().push_back(i);
    }
    let mut tagged: Vec<_> = q
        .drain(..)
        .map(|t| {
            let rank = positions.get_mut(t.id.as_str()).and_then(VecDeque::pop_front).unwrap_or(usize::MAX);
            (rank, t)
        })
        .collect();
    tagged.sort_by_key(|(rank, _)| *rank);
    q.extend(tagged.into_iter().map(|(_, t)| t));
}

impl App {
    pub(super) fn restore_session(&mut self) {
        let s = &mut self.set;
        let mut queued = HashSet::new();
        self.dl_queue =
            std::mem::take(&mut s.pending_downloads).into_iter().filter(|t| !self.dl.has(&t.id) && queued.insert(t.id.clone())).collect();
        s.failed_downloads.retain(|t| !self.dl.has(&t.id) && queued.insert(t.id.clone()));
        self.now = s.now.take();
        self.paused = true;
        self.resume_at = self.now.as_ref().filter(|_| !s.resume_next).map(|_| s.pos.max(0.0));
        let mut q = std::mem::take(&mut s.queue);
        self.up_next = q.split_off(s.queued_by_user.min(q.len())).into();
        self.user_q = q.into();
        self.context = std::mem::take(&mut s.context);
        self.unshuffled = s.unshuffled.take().filter(|_| s.shuffle);
        self.up_next_name = std::mem::take(&mut s.queue_name);
        if !s.mix_title.is_empty() {
            self.up_next_name = s.mix_title.clone();
            self.mix = Some(Mix { title: std::mem::take(&mut s.mix_title), done: std::mem::take(&mut s.mix_done) });
        } else if self.up_next_name.is_empty() && !self.up_next.is_empty() {
            self.up_next_name = "your last session".into();
        }
    }

    pub(super) fn snapshot(&mut self) {
        self.set.pending_downloads = self
            .dl_active
            .iter()
            .filter(|j| !j.progress.cancel.load(Ordering::Relaxed))
            .map(|j| &j.track)
            .chain(&self.dl_queue)
            .cloned()
            .collect();
        self.set.now = self.now.clone();
        self.set.pos = self.shown_pos();
        self.set.queued_by_user = self.user_q.len();
        self.set.queue = self.user_q.iter().chain(&self.up_next).cloned().collect();
        self.set.queue_name = self.up_next_name.clone();
        self.set.context = self.context.clone();
        self.set.unshuffled = self.unshuffled.clone();
        self.set.mix_title = self.mix.as_ref().map(|m| m.title.clone()).unwrap_or_default();
        self.set.mix_done = self.mix.as_ref().map(|m| m.done.clone()).unwrap_or_default();
    }

    pub(super) fn set_sleep(&mut self, timer: SleepTimer) {
        self.sleep = timer;
        if timer == SleepTimer::EndOfSong {
            self.drop_preload();
        }
        self.ctx.request_repaint();
    }

    pub(super) fn sleep_tick(&mut self, now: Instant) {
        let SleepTimer::Until(deadline) = self.sleep else { return };
        if now < deadline {
            self.ctx.request_repaint_after(deadline - now);
            return;
        }
        self.sleep = SleepTimer::Off;
        self.pause();
        self.say("Sleep timer paused playback");
    }

    pub(super) fn finish_for_sleep(&mut self) {
        self.sleep = SleepTimer::Off;
        self.pause();
        self.drop_preload();
        self.set.resume_next = self.upcoming().is_some() || self.set.autoplay || (self.set.repeat == Repeat::All && !self.context.is_empty());
        self.say("Sleep timer stopped at the end of the song");
    }

    pub(super) fn set_autoplay(&mut self, on: bool) {
        self.set.autoplay = on;
        if on {
            self.keep_radio_filled();
        } else {
            self.radio_for = None;
            if self.waiting_radio {
                self.waiting_radio = false;
                self.paused = true;
            }
            self.up_next.retain(|t| !self.set.autoplay_ids.contains(&t.id));
            self.set.autoplay_ids.clear();
            self.drop_preload();
        }
        self.dirty();
    }

    pub(super) fn radio_result(&mut self, token: u64, result: Result<Vec<Track>, String>) {
        if !self.set.autoplay || self.radio_for.as_ref().is_none_or(|(_, t)| *t != token) {
            return;
        }
        let (seed, _) = self.radio_for.take().unwrap();
        let waiting = std::mem::take(&mut self.waiting_radio);
        let mut known: HashSet<String> =
            self.up_next.iter().chain(&self.user_q).chain(self.played.iter().rev().take(50)).chain(&self.now).map(|t| t.id.clone()).collect();
        known.insert(seed);
        let take = if self.mix.is_some() && self.up_next.is_empty() { 50 } else { 25 };
        let failure = result.as_ref().err().cloned();
        let fresh: Vec<_> = result.unwrap_or_default().into_iter().filter(|t| known.insert(t.id.clone())).take(take).collect();
        if !fresh.is_empty() {
            if self.mix.is_none()
                && self.context.is_empty()
                && let Some(n) = &self.now
            {
                let m = Mix::of(n);
                self.up_next_name = m.title.clone();
                self.mix = Some(m);
            }
            self.set.autoplay_ids.extend(fresh.iter().map(|t| t.id.clone()));
            self.up_next.extend(fresh);
        }
        if waiting {
            self.status = None;
            if self.upcoming().is_some() {
                self.next();
            } else {
                self.paused = true;
                self.say(failure.map(|e| format!("Autoplay failed: {e}")).unwrap_or_else(|| "No more songs found".into()));
            }
        }
        self.dirty();
    }

    pub(super) fn advanced_to(&mut self, to: u64, automatic: bool) {
        if self.preload.as_ref().is_none_or(|p| p.token != to) {
            return;
        }
        self.forget_queue_undo();
        let p = self.preload.take().unwrap();
        if self.test.is_some() {
            self.advanced.push(to);
        }
        self.auto_advanced = automatic;
        if !p.repeat_one {
            self.push_played();
            let q = if p.from_user { &mut self.user_q } else { &mut self.up_next };
            if q.front().is_some_and(|t| t.id == p.track.id) {
                q.pop_front();
            }
            if !p.from_user {
                self.set.autoplay_ids.remove(&p.track.id);
            }
            self.radio_for = None;
        }
        self.remember_recent(&p.track);
        self.now = Some(p.track);
        self.now_slot = p.slot;
        self.keep_radio_filled();
        self.dirty();
    }

    pub(super) fn pause(&mut self) {
        self.paused = true;
        self.mix_wait = None;
        if self.waiting_radio {
            self.waiting_radio = false;
            self.set.resume_next = true;
        }
        if self.now_slot.is_some() {
            self.deck.set_paused(true);
        }
        self.dirty();
    }
}

//! Windows media integration (System Media Transport Controls): the keyboard's media
//! keys, and the now-playing card in the Windows volume flyout / lock screen, with
//! play-pause, next, previous and seeking from there.
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs, SystemMediaTransportControls,
    SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    SystemMediaTransportControlsTimelineProperties,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
use windows::core::{HSTRING, Ref, Result};

#[derive(Clone, Copy, Debug)]
pub enum Button {
    Play,
    Pause,
    Toggle,
    Next,
    Prev,
    Stop,
    Seek(f64),
}

pub struct Smtc {
    c: SystemMediaTransportControls,
    shown: (String, Option<bool>),
}

fn span(secs: f64) -> TimeSpan {
    TimeSpan { Duration: (secs.max(0.0) * 1e7) as i64 }
}

impl Smtc {
    /// Attach to the window `hwnd`; `on` gets every button press (from a system thread).
    pub fn new(hwnd: isize, on: impl Fn(Button) + Send + Sync + Clone + 'static) -> Result<Smtc> {
        let interop = windows::core::factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        let c: SystemMediaTransportControls = unsafe { interop.GetForWindow(HWND(hwnd as *mut _))? };
        c.SetIsEnabled(true)?;
        c.SetIsPlayEnabled(true)?;
        c.SetIsPauseEnabled(true)?;
        c.SetIsNextEnabled(true)?;
        c.SetIsPreviousEnabled(true)?;
        c.SetIsStopEnabled(true)?;
        let o = on.clone();
        c.ButtonPressed(&TypedEventHandler::new(
            move |_: Ref<SystemMediaTransportControls>, a: Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
                if let Ok(a) = a.ok() {
                    let b = match a.Button()? {
                        SystemMediaTransportControlsButton::Play => Button::Play,
                        SystemMediaTransportControlsButton::Pause => Button::Pause,
                        SystemMediaTransportControlsButton::Next => Button::Next,
                        SystemMediaTransportControlsButton::Previous => Button::Prev,
                        SystemMediaTransportControlsButton::Stop => Button::Stop,
                        _ => Button::Toggle,
                    };
                    o(b);
                }
                Ok(())
            },
        ))?;
        c.PlaybackPositionChangeRequested(&TypedEventHandler::new(
            move |_: Ref<SystemMediaTransportControls>, a: Ref<PlaybackPositionChangeRequestedEventArgs>| {
                if let Ok(a) = a.ok() {
                    on(Button::Seek(a.RequestedPlaybackPosition()?.Duration as f64 / 1e7));
                }
                Ok(())
            },
        ))?;
        Ok(Smtc { c, shown: (String::new(), None) })
    }

    /// Show this song (title, artist, album); `playing` None = stopped.
    pub fn show(&mut self, id: &str, title: &str, artist: &str, album: &str, playing: Option<bool>) {
        let _ = self.try_show(id, title, artist, album, playing);
    }

    fn try_show(&mut self, id: &str, title: &str, artist: &str, album: &str, playing: Option<bool>) -> Result<()> {
        if self.shown.0 != id {
            let u = self.c.DisplayUpdater()?;
            u.SetType(MediaPlaybackType::Music)?;
            let m = u.MusicProperties()?;
            m.SetTitle(&HSTRING::from(title))?;
            m.SetArtist(&HSTRING::from(artist))?;
            m.SetAlbumTitle(&HSTRING::from(album))?;
            u.Update()?;
            self.shown.0 = id.to_string();
        }
        if self.shown.1 != playing {
            self.c.SetPlaybackStatus(match playing {
                Some(true) => MediaPlaybackStatus::Playing,
                Some(false) => MediaPlaybackStatus::Paused,
                None => MediaPlaybackStatus::Stopped,
            })?;
            self.shown.1 = playing;
        }
        Ok(())
    }

    /// The flyout's progress bar.
    pub fn timeline(&self, pos: f64, dur: f64) {
        let set = || -> Result<()> {
            let t = SystemMediaTransportControlsTimelineProperties::new()?;
            t.SetStartTime(span(0.0))?;
            t.SetEndTime(span(dur))?;
            t.SetMinSeekTime(span(0.0))?;
            t.SetMaxSeekTime(span(dur))?;
            t.SetPosition(span(pos.min(dur)))?;
            self.c.UpdateTimelineProperties(&t)
        };
        let _ = set();
    }
}

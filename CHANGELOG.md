# Changelog

## 0.16.1 · 2026-12-13
- Install the player and video helper together from one Windows setup file.
- Check for updates and download the next release from GitHub without Git, Rust or an account.
- Share the Windows download link from Settings.

## 0.16.0 · 2026-12-13
- Search your library by song, artist, album or playlist. Use Find in list to jump to a song in a long playlist.
- Open Queue from the top bar. Save it as a playlist or clear upcoming songs. Undo restores removed songs, deleted playlists and cleared history.
- Set a sleep timer for 15 to 90 minutes or stop at the end of the song.
- Pause and seek work while a song loads. Late results respect your latest choice, even during Autoplay.
- Restarting keeps the full queue, your own picks, shuffle order and repeat list.
- Single letters no longer control playback. Ctrl+M mutes and F11 switches the video to full screen. Typing in a text box leaves playback alone.
- Pause downloads, retry failures and keep pending downloads across restarts. Songs with the same filename get separate files.
- Faster scrolling through large libraries. Failed searches and Explore requests can be retried.

## 0.15.1 · 2026-12-08
- Closing Siege Music while an update builds no longer drops it: the build finishes in the background and the next start runs the new version

## 0.15.0 · 2026-12-06
- Lyrics on the watch page: a Lyrics tab next to Up next
- The line being sung lights up and stays in view. Click a line to play from there
- Timed lyrics come from LRCLIB; when it has none, YouTube Music's own lyrics show (not timed)

## 0.14.0 · 2026-12-06
- Chapters on the video player: a video with timestamps in its YouTube description has its scrub bar split at each one, like YouTube's
- Hover the bar to see the chapter's name above the time. The playing chapter's name shows after the time
- Updates follow the branch the app was built from (`master`, or your own branch)

## 0.13.0 · 2026-12-03
- Much lighter: about 15 MB of memory in all (was ~70 MB) while a video plays
- Album-cover videos (most songs) now cost almost no CPU: a still picture is decoded once every few seconds, not 25 times a second
- Videos on the watch page stream at 720p on a laptop screen (1080p when the player is bigger)
- The picture is scaled on the GPU in a single draw, with less CPU work per frame

## 0.12.0 · 2026-12-03
- Video controls on the picture: hover it for a scrub bar, play / pause, back and forward 10 s, previous, next and full screen
- Drag or click the bar to jump. It shows the time under the pointer
- The video button in the player bar goes back to Home when the video page is open

## 0.11.0 · 2026-12-03
- Updates from inside the app: You > Settings > Check now, or the update button in the top bar
- It checks GitHub at start and every 6 hours. Turn that off under Check for updates
- One click builds the update in the background. A second click restarts into it, and the song picks up where it was
- `siege-music --update` does the same from a terminal

## 0.10.0 · 2026-12-02
- YouTube's layout in Siege Music's own look
- Video plays inside the app
- Under 1% CPU while playing

## 0.9.2 · 2026-12-02
- Launch splash, with the painting as the logo
- Music videos

## 0.9.1 · 2026-12-02
- The equalizer works with one click and boosts like a real boost

## 0.9.0 · 2026-12-02
- Mixes, shown whole like YouTube's mix panel

## 0.8.0 · 2026-12-02
- Video, decoded on the GPU in its own window

## 0.7.0 · 2026-12-02
- Listen together, no setup

## 0.6.0 · 2026-12-02
- Songs you play are cached on disk

## 0.5.1 · 2026-12-02
- Half the memory. Audio plays as it arrives

## 0.5.0 · 2026-12-01
- YouTube's recommendations, Explore, all of YouTube

## 0.4.1 · 2026-12-01
- Equalizer
- Faster first clicks

## 0.4.0 · 2026-12-01
- Import a Spotify library, song by song

## 0.3.1 · 2026-12-01
- Downloads are verified

## 0.3.0 · 2026-12-01
- CPU-drawn window, own audio engine, full player

# Siege Music for Windows

**[Download Siege Music](https://github.com/tutlouise/siege-music-releases/releases/latest/download/SiegeMusicSetup.exe)** · [Share the download page](https://tutlouise.github.io/siege-music-releases/) · [Releases and checksums](https://github.com/tutlouise/siege-music-releases/releases/latest)

An independent Windows player for YouTube Music. Play songs and videos, follow synced lyrics, queue a playlist and listen with friends. No GitHub or YouTube sign-in is needed.

## Install

1. Download **SiegeMusicSetup.exe** on a 64-bit Windows 10 or 11 PC.
2. Open it and choose **Install**. Setup installs the music player and video helper for your Windows account.
3. Open **Siege Music** from Start. Search for a song to play.

The installer is unsigned. Windows may show an [unknown publisher warning](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation). To check your copy, run `Get-FileHash .\SiegeMusicSetup.exe -Algorithm SHA256` in PowerShell from the download folder and compare it with the [release checksums](https://github.com/tutlouise/siege-music-releases/releases/latest/download/SHA256SUMS.txt).

## Share music

- **Send a friend the app** through **You → Settings → Copy download link**.
- **Listen together** using the people icon in the top bar. Start a session, then share its link privately. Your friend opens Siege Music, copies that link and returns to the player to join. Anyone with the session link can control playback.
- **Save a queue** from the queue menu. The timer button can stop playback at the end of the current song.

## Updates and removal

Go to **You → Settings → Check now**. If a newer installer is available, **Download** opens it in your browser. Close Siege Music before running the installer. The same [download link](https://tutlouise.github.io/siege-music-releases/) always points to the current Windows release.

To uninstall, go to **Settings → Apps → Installed apps** in Windows. Removing the player leaves your data and downloaded music in place.

## Privacy

The player stores settings, history, playlists and the download index in `%APPDATA%\siege-music`. Audio is cached under `%LOCALAPPDATA%\siege-music`. Offline downloads go to your Music folder.

- Searches and playback use YouTube services. Lyrics requests send song information to LRCLIB. Availability varies by track and region.
- Listen Together uses ntfy.sh to relay encrypted playback updates. The session key travels in the link. Keep the link private.
- When automatic update checks are enabled, Siege Music asks GitHub for the latest public release. Turn off **Check for updates** in Settings to check manually.
- The download page uses GitHub Pages. It loads its artwork locally and uses no analytics scripts.

Siege Music is independent of YouTube. Use the player for content you have permission to access and save.

## Build from source

Each release includes a source ZIP with the matching project files, packaging scripts and the dependency archives from Cargo.lock. GitHub's automatic source archives contain only the project tree.

On 64-bit Windows with Rust MSVC, the C++ build tools and Windows SDK installed, use PowerShell in the source folder.

```powershell
.\scripts\build.ps1
```

For a build without network access, extract the full source ZIP to a short path, run `python scripts/offline.py` with Python 3.12 or later, then run `.\scripts\build.ps1 -Offline`. The script builds both release programs and runs their standard tests. The executables are in `target\x86_64-pc-windows-msvc\release`.

For a new release from a clean Git checkout, fetch the pinned crates with `cargo fetch --locked`, install NSIS 3 and run these after the build.

```powershell
python scripts/package.py notices
python scripts/package.py source
python scripts/package.py installer
python scripts/package.py checksums
```

The output folder is `target\dist`. Keep the installer name unchanged so existing links and update checks continue to work.

## License

Siege Music source is available under [GPL-3.0-or-later](LICENSE). The installer includes third-party notices. Dependency licenses and sources are included in the full source archive.

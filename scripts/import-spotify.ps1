<#
.SYNOPSIS
  Bring your Spotify library into Siege Music, song by song.

.DESCRIPTION
  1. Export your Spotify library:
       - Fast: open https://exportify.net, log in with Spotify, click "Export All".
         You get a .zip with one CSV per playlist (Liked Songs included).
       - Or: Spotify > Account > Privacy > "Download your data" (takes a few days);
         use the folder with YourLibrary.json and Playlist1.json.
  2. Run:  .\scripts\import-spotify.ps1 <the .zip or folder>   (Siege Music may stay open)
  Each song is matched on YouTube Music and put in Liked songs / a playlist of the
  same name. Running it again only adds what's missing. The report (CSV) lists every
  pick with how sure it was; "check" rows are worth a look.

.PARAMETER Path
  The Exportify .zip / CSV folder, or the Spotify data export folder.
  Defaults to the newest spotify*.zip / exportify*.zip in Downloads.

.PARAMETER DryRun
  Match and write the report, but don't change your library.
#>
param([string]$Path, [switch]$DryRun)

$exe = Join-Path $env:LOCALAPPDATA "Programs\Siege Music\siege-music.exe"
if (-not (Test-Path $exe)) { Write-Error "Siege Music isn't installed at $exe"; exit 1 }
if (-not $Path) {
    $dl = Join-Path $env:USERPROFILE "Downloads"
    $Path = Get-ChildItem $dl -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^(spotify|exportify|spotify_playlists|my_spotify_data).*\.zip$' } |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
    if (-not $Path) { Write-Error "No export found in Downloads. Pass the path: .\scripts\import-spotify.ps1 <zip or folder>"; exit 1 }
    Write-Host "Using $Path"
}

$a = @("--import-spotify", "`"$((Resolve-Path $Path).Path)`"")
if ($DryRun) { $a += "--dry-run" }
$p = Start-Process $exe -ArgumentList $a -NoNewWindow -Wait -PassThru
$report = Join-Path $env:APPDATA "siege-music\spotify-import-report.csv"
if ($p.ExitCode -eq 0 -and (Test-Path $report)) {
    $rows = Import-Csv $report
    $check = @($rows | Where-Object verdict -ne 'sure')
    if ($check.Count) {
        Write-Host "`nWorth a look ($($check.Count)):"
        $check | Select-Object -First 40 | Format-Table list, spotify_title, spotify_artist, youtube_title, youtube_artist, verdict -AutoSize | Out-String -Width 200 | Write-Host
    }
}
exit $p.ExitCode

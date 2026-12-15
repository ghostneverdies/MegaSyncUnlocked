<div align="center">

<img src="docs/assets/icon.png" alt="MegaSyncUnlocked" width="128" height="128">

# MegaSyncUnlocked

Back up folders and whole disks to MEGA, with a version history you control.

[![Release](https://img.shields.io/github/v/release/ghostneverdies/MegaSyncUnlocked?style=for-the-badge&color=d9272e&label=release)](https://github.com/ghostneverdies/MegaSyncUnlocked/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/ghostneverdies/MegaSyncUnlocked/total?style=for-the-badge&color=2b2d31&label=downloads)](https://github.com/ghostneverdies/MegaSyncUnlocked/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/ghostneverdies/MegaSyncUnlocked/release.yml?style=for-the-badge&label=build)](https://github.com/ghostneverdies/MegaSyncUnlocked/actions/workflows/release.yml)
[![License](https://img.shields.io/github/license/ghostneverdies/MegaSyncUnlocked?style=for-the-badge&color=2b2d31)](LICENSE)

![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?style=flat-square&logo=windows&logoColor=white)
![.NET 8](https://img.shields.io/badge/.NET-8.0-512BD4?style=flat-square&logo=dotnet&logoColor=white)
![WebView2](https://img.shields.io/badge/UI-WebView2-0F9D58?style=flat-square)
![Stars](https://img.shields.io/github/stars/ghostneverdies/MegaSyncUnlocked?style=flat-square&color=2b2d31)
![Last commit](https://img.shields.io/github/last-commit/ghostneverdies/MegaSyncUnlocked?style=flat-square&color=2b2d31)

[![Download installer](https://img.shields.io/badge/Download-Installer-d9272e?style=for-the-badge&logo=windows&logoColor=white)](https://github.com/ghostneverdies/MegaSyncUnlocked/releases/latest/download/MegaSyncUnlocked-Setup.exe)
[![Download portable](https://img.shields.io/badge/Download-Portable%20ZIP-2b2d31?style=for-the-badge&logo=files&logoColor=white)](https://github.com/ghostneverdies/MegaSyncUnlocked/releases/latest/download/MegaSyncUnlocked-Portable.zip)

</div>

<br>

<div align="center">
  <img src="docs/screenshots/files.png" alt="Files and versions" width="780">
</div>

## What it does

MegaSyncUnlocked watches the folders you pick and uploads changes to your MEGA account as ordinary files. It does not mirror deletions. Every time a file changes, the new content is saved as a separate version, so you can go back to an earlier copy of a document, or rewind a whole folder to how it looked at a given time.

It is built for the case where regular sync is the wrong tool: you want a safety net behind your files, not a second copy that changes whenever the first one does.

- **Versioned uploads.** Each snapshot goes to `History/` with a timestamp and content hash in the name. The newest copy is also kept under `Current/`, so you can browse your files in the MEGA web app without any special tools.
- **Rewind.** Pick a folder and a point in time, and restore everything as it was.
- **Recycle bin.** Files you delete locally are kept on MEGA for 1 day, 1 week, 30 days or forever, and can be restored from the app.
- **Quiet by design.** Files are uploaded only after they stop changing, with a cooldown between snapshots, so a file you are actively editing does not produce hundreds of versions.
- **Tray popup.** Storage, transfer progress and recent uploads are one click away from the system tray.
- **Transfers page.** Live upload progress and the list of recent and failed transfers.
- **Exclusions.** Common noise such as `.git`, `node_modules`, `bin`, `obj`, temporary files and `Thumbs.db` is skipped by default. Both lists are editable.
- **Updates.** The app checks GitHub for a new release every 12 hours and updates itself, whether you use the installer or the portable build.

## Install

### Requirements

- Windows 10 or 11, 64-bit
- [.NET 8 Desktop Runtime (x64)](https://dotnet.microsoft.com/download/dotnet/8.0)
- Microsoft Edge WebView2 Runtime, which is already present on Windows 11 and most up to date Windows 10 systems

The release builds are framework-dependent, which keeps the download small. If the runtime is missing, the installer will tell you and point you to the download page.

### Installer

Download `MegaSyncUnlocked-Setup.exe` from the [latest release](https://github.com/ghostneverdies/MegaSyncUnlocked/releases/latest) and run it. It installs for the current user by default and does not need administrator rights. The setup asks whether to start the app when you sign in to Windows, and that option is on by default.

### Portable

Download `MegaSyncUnlocked-Portable.zip`, extract it anywhere and run `MegaSyncUnlocked.exe`. Apart from the app's data directory (see below) and some temporary files, nothing is written outside the extracted folder. Portable copies update themselves in place and do not touch the startup list unless you turn on **Start with Windows** in Settings.

Each release also lists a `SHA256SUMS.txt` file if you want to verify the downloads.

## Getting started

1. Open the app and sign in on the **Account** page with your MEGA email and password. You can also paste a session token instead.
2. Click **Add folder** and choose a folder or a whole drive.
3. Leave it running. The first scan uploads everything that is not excluded, after which only changes are uploaded.

Everything is stored under `/Apps/MegaSyncUnlocked` on your MEGA account. The folder name can be changed in Settings.

<div align="center">
  <img src="docs/screenshots/tray.png" alt="Tray popup" width="320">
  &nbsp;&nbsp;
  <img src="docs/screenshots/transfers.png" alt="Transfers page" width="520">
</div>

## How versioning works

1. A file changes on disk.
2. The app waits until it has been quiet for a while (45 seconds by default) and has not been snapshotted too recently (5 minutes by default).
3. The file is uploaded to `History/<path>/<timestamp>__<hash>__<name>` and the latest copy is placed in `Current/<path>`.
4. The first snapshot of each day is kept as a daily checkpoint. Other versions are limited to 20 per day by default, and checkpoints are kept for 30 days by default.

All of these numbers are on the **Settings** page.

## Your data

| What | Where |
| --- | --- |
| Settings, backup index, logs | `%LOCALAPPDATA%\MegaSyncUnlocked` |
| Saved credentials | Encrypted with Windows DPAPI, readable only by your Windows account |
| Backed up files | `/Apps/MegaSyncUnlocked` in your MEGA account |

If you sign out of MEGA from the website while the app is running, the app signs in again on its own when it has a saved password. Otherwise it keeps your pending files queued and asks you to sign in.

## Building from source

You need Windows and the .NET 8 SDK.

```powershell
git clone https://github.com/ghostneverdies/MegaSyncUnlocked.git
cd MegaSyncUnlocked
dotnet run
```

To produce the same files as a release:

```powershell
dotnet publish -c Release -r win-x64 --self-contained false -o artifacts\publish
iscc /DAppVersion=1.0.0 /DPublishDir=%CD%\artifacts\publish packaging\MegaSyncUnlocked.iss
```

The second command needs [Inno Setup 6](https://jrsoftware.org/isinfo.php). The installer is written to `dist\`.

## Releasing

Releases are built by the [Release workflow](.github/workflows/release.yml). Pushing a tag such as `v1.0.1` builds the installer and the portable ZIP on a Windows runner and attaches both, plus checksums, to a GitHub release. The tag is the version number. Running the workflow by hand builds the same files as downloadable artifacts without publishing anything.

```powershell
git tag v1.0.1
git push origin v1.0.1
```

## Notes

MegaSyncUnlocked is an independent project. It is not made, endorsed or supported by MEGA, and it is not a replacement for the official MEGA desktop app. Keep important data in more than one place.

## Built with

- [MegaApiClient](https://github.com/gpailler/MegaApiClient) for talking to MEGA
- [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/) for the interface
- [H.NotifyIcon](https://github.com/HavenDV/H.NotifyIcon) for the tray icon
- [WPF-UI](https://github.com/lepoco/wpfui)
- [Inno Setup](https://jrsoftware.org/isinfo.php) for the installer

## License

[MIT](LICENSE) &copy; 2026 GHO5T

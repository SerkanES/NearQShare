<p align="center"><img src="assets/nearqshare.png" width="96" alt=""></p>
<h1 align="center">NearQShare</h1>
<p align="center">Sends and receives files between a Windows PC and phones, with Quick Share or a web browser.</p>

![The NearQShare window](docs/main-window.png)

NearQShare is one portable program for Windows. It works in two ways:

* **Quick Share**, with the Quick Share that Android phones already have. There is nothing to install on the phone.
* **Web portal**, for iPhones and anything else with a browser on the same Wi-Fi. Scan the code, or type the address and the PIN.

Files go straight between the two devices over your own network. There is no account and no cloud.

## Download

Get `NearQShare.exe` from the [latest release](https://github.com/SerkanES/NearQShare/releases/latest) and start it. There is nothing to install. Keep it in a folder of its own, because it saves its settings beside itself.

The program is not signed, so Windows may show a blue "Windows protected your PC" window the first time. If you got it from this page, choose **More info**, then **Run anyway**. The release page lists the file's SHA-256, to compare with `Get-FileHash NearQShare.exe`.

## Features

* Sends and receives in both directions, both ways
* Files can be dropped on the window, on the program's icon or on its desktop shortcut
* Asks before it accepts files over Quick Share, and shows the same PIN as the phone
* Can wait in the notification area, and comes up when a phone sends something
* Can start with Windows
* Portable: settings stay in a folder beside the program, with a device name and a save folder for each PC

## Requirements

* Windows 10 or 11, 64-bit
* The Microsoft Edge WebView2 Runtime, which Windows 11 includes
* The PC and the phone on the same network

On the first start, Windows Firewall may ask for permission. Allow it for the kind of network you are on, or phones can't reach the PC.

## How to use it

### Send to an Android phone

1. Add files, or drop them on the window.
2. Open Quick Share on the phone and let everyone nearby see it.
3. Pick the phone under **Nearby Phones**.
4. Accept on the phone.

### Receive from an Android phone

1. Switch **Receiving** on.
2. On the phone, select the files, tap **Share**, then **Quick Share**, and pick the name of your PC.
3. Check that both show the same PIN, and accept on the PC.

![A phone asks to send three files](docs/receive-request.png)

### iPhones and other devices

1. Scan the code under **Transfer via Web Portal** with the phone's camera. Or open the address in a browser and type the PIN.
2. **Send to PC** uploads files. **Get from PC** lists the files added in the PC's window.

The code is only for the web portal, not for Quick Share. The PIN changes every 30 minutes. Chrome may warn that a download is not secure, because the page uses plain HTTP. Choose to keep the file.

<img src="docs/phone-page.png" width="560" alt="The web portal on a phone">

## Settings

![The settings page](docs/settings.png)

| Setting | What it does |
| --- | --- |
| Device name on this PC | The name phones see. Each PC keeps its own. |
| When receiving is on | Always visible, or for 10 minutes at a time |
| Web portal, and its port | Switches the web page off, or moves it to another port |
| Run when Windows starts | On the screen or in the notification area. Set for each PC. |
| When clicking on [X] button | Ends the program, or hides it in the notification area |
| Create a shortcut at desktop | Puts a NearQShare shortcut on the desktop |

Settings are kept in `NearQShare-data` beside the program, or in `%APPDATA%\NearQShare` where that can't be written to. Settings of versions up to 0.6, when the program was called Nearwave, are taken over. Received files go to `DodgeDrop` in Downloads until you choose another folder.

## Privacy and safety

| Transfer | Encrypted | Checked for damage |
| --- | --- | --- |
| Quick Share, both directions | Yes | Every message is signed and checked by the receiver |
| Web portal, phone to PC | No | Every part has a SHA-256 checksum, and damaged parts are refused |
| Web portal, PC to phone | No | Only by the network itself |

The web portal needs the PIN, and stops accepting guesses after several wrong ones. Its files stay on the local network but are not encrypted on it, so use it on networks you trust.

## Build

You need Rust with the `x86_64-pc-windows-msvc` target, and Visual Studio Build Tools with C++ and a Windows SDK.

```powershell
cargo build --release
```

The program is then `target\x86_64-pc-windows-msvc\release\NearQShare.exe`.

`release.sh` makes the published build, which leaves out the folder names of the PC it is built on.

```powershell
cargo test
cargo test -- --ignored   # a Quick Share transfer from this PC to itself, opens a network listener
```

| Where | What |
| --- | --- |
| `src/state.rs` | Everything the window shows |
| `src/quickshare.rs` | Drives the Quick Share library |
| `src/portal.rs` | Web portal server |
| `src/tray.rs`, `src/autostart.rs` | Icon by the clock, start with Windows |
| `src/main.rs` | Window, dialogs, requests from the page |
| `ui/index.html`, `ui/portal.html` | The PC window and the phone's page |
| `assets/make-icon.py` | Draws the icon files |
| `vendor/rqs_lib` | Quick Share protocol |

## License and credits

GPL-3.0, see [LICENSE](LICENSE). The Quick Share protocol comes from [rquickshare](https://github.com/asulwer/rquickshare) by martichou, asulwer and contributors. [NOTICE.md](NOTICE.md) has the details, and the fonts and icons used.

NearQShare is not connected with Google, Samsung or Apple.

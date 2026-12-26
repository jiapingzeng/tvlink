# tvlink

Use your LG TV as a computer monitor without reaching for the remote.

![tvlink's window, with profiles, picture mode, brightness and volume](docs/home.png)

- The TV turns on and off with your computer.
- It can stay off while you stream from the computer with Sunshine or use remote desktop (Windows).
- It runs quietly in the background as a service, so this works even when the tvlink window is closed.
- Change picture and game settings from your desktop.
- Make profiles for your display and TV, and switch by hand or when a program starts (Windows).
- Changes that could black out the screen undo themselves after 15 seconds, unless you keep them.

## Install

Download the latest version from the [Releases page](https://github.com/jiapingzeng/tvlink/releases).

- **Windows:** open the file ending in `setup.exe`. If Windows warns about an unknown publisher,
  choose **More info**, then **Run anyway**.
- **Mac and Linux:** these are new and have not been tried with a real TV yet. Unpack the download,
  open a terminal in its folder, and run `sudo ./install.sh`. If your Mac blocks tvlink, allow it under
  **System Settings → Privacy & Security**.

## Connect your TV

1. Turn on the TV. It must be on the same network as your computer.
2. Open tvlink and choose **Find TVs**, then **Pair**.
3. Accept the message on the TV with its remote.
4. In tvlink, open **Follow this PC** and choose the input your computer is plugged into.

## If something doesn't work

- **The TV doesn't turn on:** in the TV's settings, switch on **Turn on via Wi-Fi**, and
  **Always Ready** or **Quickstart+** if it has one of them.
- **tvlink can't find the TV any more:** its network address may have changed. In tvlink, open
  **Settings**, choose **Forget this TV**, and pair again.
- **A setting has a warning sign:** your TV doesn't share that setting's value, so tvlink shows
  what you last chose in tvlink.

Still stuck? [Report a problem](https://github.com/jiapingzeng/tvlink/issues).

---

Free and open source ([MIT license](LICENSE)). Not made by or connected to LG.
Developers: see [CONTRIBUTING.md](CONTRIBUTING.md).

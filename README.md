<p align="center">
  <img src=".github/assets/banner.png" alt="Tapline - Click. Enter. Repeat." width="100%">
</p>

<p align="center">
  <a href="https://github.com/HanyJr/tapline/releases/latest/download/Tapline-Windows-Setup.exe"><img src=".github/assets/download-windows.png" alt="Download for Windows" height="56"></a>
  &nbsp;
  <a href="https://github.com/HanyJr/tapline/releases/latest/download/Tapline-Mac.dmg"><img src=".github/assets/download-mac.png" alt="Download for Mac" height="56"></a>
</p>

<p align="center">
  <b>Version 1.5.0</b> &nbsp;·&nbsp; Free &nbsp;·&nbsp; Windows 10 and 11 &nbsp;·&nbsp; macOS 11 or later &nbsp;·&nbsp; <a href="https://hanyjr.github.io/tapline/">Website</a> &nbsp;·&nbsp; <a href="https://github.com/HanyJr/tapline/releases">All releases</a>
</p>

<br>

## What it does

Tapline runs a short sequence of clicks and key presses, repeats it as many times as you set, and can **start on its own when part of your screen changes**. Record what you do once, or build the steps yourself. One key starts it, the same key stops it, and <kbd>Esc</kbd> stops everything.

## Features

| | |
|---|---|
| **Watch mode** | **Button by name** (Windows): type the button's words, like *New leads*, and Tapline finds it in any window on either screen, watches its color every 20 ms, presses it the moment it turns your color, then presses a follow-up button like *Confirm* (or Enter). Every press is logged with how many milliseconds it took. Or snip an area of the screen like a partial screenshot. When it **looks like your snapshot** or **changes from it** (a new badge, number or color), Tapline clicks it (or a spot you choose), presses a key if you want, then waits for it to go back to normal and a cooldown. Its own workflow, all on the Watch tab. |
| **Record** | Press Record, do your clicks, keys and typing once, press Stop. Tapline turns it into steps with the same timing, saved as a new preset. |
| **Steps** | Build a sequence: click (left, right or double), press a key with Ctrl / Shift / Alt / Cmd, type text, or wait. Each step has its own pause. |
| **Make sure it worked** | For any click, Tapline checks that something changed near it, such as a popup opening or a button changing. If not, it clicks again, up to the number of tries you set, and stops with a clear message if it still didn't work. |
| **Ghost preview** | Press Preview to see numbered markers and the mouse path on your screen for 3 seconds, without clicking anything. |
| **Mini bar** | A small floating bar with the count, Watch status and Run/Stop. Open the full window only when you need it. |
| **Share as code** | Turn a preset into a short code, paste it in a chat, and a teammate adds the same setup with Add from code. |
| **Accent colors** | Gold, blue, green or rose, in light and dark mode. |
| **Mouse travel time** | Set how many milliseconds the mouse takes to glide to each spot, or 0 to jump instantly. |
| **Rounds and timing** | Repeat 1 to 999 times, with 0 seconds to 10 minutes between rounds. |
| **Presets** | Save several setups, such as "Daily reward" and "Refresh page", and switch in one click. |
| **Your own key** | Start and stop with F1 to F12, with or without Ctrl, Shift or Alt. Works from any window. |
| **Emergency stop** | <kbd>Esc</kbd> stops the run and switches Watch off. Or slam the mouse into any screen corner. |
| **Sound and notification** | Know the moment Watch starts a run. |
| **History** | See today's runs and when the last one happened. |
| **Tray / menu bar** | Close the window and keep Tapline running. Run, watch or quit from the icon. |
| **Open at login** | Ready as soon as you turn on your computer. |
| **Update notices** | Tapline tells you when a new version is out, with a one-click download. |
| **Private** | No account and nothing sent anywhere. The only connection is the update check to GitHub. |

## Install

### Windows
1. Download **Tapline-Windows-Setup.exe** with the button above.
2. Open it. If you see *Windows protected your PC*, press **More info**, then **Run anyway**.
3. Tapline installs for your user only (no admin needed) and appears in the Start menu.

### Mac
1. Download **Tapline-Mac.dmg** with the button above. It runs on Apple Silicon and Intel.
2. Open it and drag **Tapline** into **Applications**.
3. First launch: right-click Tapline, choose **Open**, then **Open** again. On macOS 15 or later, go to *System Settings > Privacy & Security* and press **Open Anyway**.
4. Allow Tapline under *Privacy & Security > Accessibility* so it can click and type.
5. For Watch mode, also allow it under *Privacy & Security > Screen Recording*, then reopen Tapline. It only reads the area you chose.
6. For Record, allow it under *Privacy & Security > Input Monitoring*. It only listens while you are recording.

## How to use

**Run it yourself**
1. Open **Steps** and press **Set spot**, then hold the mouse over the button. It saves after 3 seconds.
2. Add any other steps you need, such as Enter or a wait.
3. On **Run**, set **Rounds** and **Wait between**, then press **Run** or your key (F8 by default).

**Record it instead**
1. Open **Steps** and press **Record**. Recording starts after a 3 second countdown.
2. Do the clicks, keys and typing once.
3. Press **Stop**, your start/stop key or <kbd>Esc</kbd>. The steps appear as a new preset, ready to edit.

**Let Watch do it by itself**

Everything for Watch is on the Watch tab, separate from Run and Steps.

*Button by name (Windows, the default there):*
1. **What to watch:** type the words on the button. *New leads* is filled in for you; change it to any other button.
2. **When to start:** pick the color that means ready (yellow by default), press **Use its color now** while the button shows it, or choose **Any other color**.
3. **What to do:** Tapline presses the button without moving your mouse, waits a random 250 to 400 ms, then presses the button named *Confirm* (or Enter if it doesn't show up). Change any of these, or run your steps instead.
4. **Extras:** words that switch Watch off when they show up, and an optional "when this shows up, press that button".
5. Press **Check now** to see if Tapline can find it, then **Start watching**. The **Watch log** shows every press and its timing.

*Picture anywhere / Exact spot (Windows and Mac):*
1. **What to watch:** press **Select area** and drag a box around the button, like a partial screenshot (or **Watch one spot**).
2. **When to start:** **Looks like the snapshot** (snip it while it shows the new state) or **Changes from it** (snip it while it looks normal). **Right now** shows how different the area is.
3. **What to do:** **Click the area** (its middle, the default), **Click a spot** you set, or **Run my steps** from the Steps tab. Choose the mouse button, the key to press after (Enter by default), the mouse travel and the pause before the key, in milliseconds.
4. Press **Start watching** and keep the area visible. Tapline runs it each time the area changes, then waits for it to go back to normal and the cooldown.

## For developers

Built with [Tauri 2](https://tauri.app) (Rust) and a plain HTML/CSS/JS interface, so the app is small and opens instantly.

```
ui/            App window
src-tauri/     Rust: sequence engine, Watch mode (screen color), hotkeys, tray, settings
docs/          Product website (GitHub Pages)
scripts/       Logo generator
```

Every push to `main` builds the Windows installer and the universal Mac app on GitHub Actions and attaches them to a draft release, including copies named `Tapline-Windows-Setup.exe` and `Tapline-Mac.dmg` that the download links use. To build locally: install Rust and Node 22, then run `npm ci` and `npx tauri build`.

<br>

<p align="center"><sub>Copyright 2026 HanyJr</sub></p>

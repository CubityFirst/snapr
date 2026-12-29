# snapr guide

Everything snapr does, in detail. For an overview see the [README](../README.md).

## Capturing

Press the hotkey (`Alt + Shift + S` by default) and every monitor freezes.
**Drag** a region and let go to take the screenshot (works across
monitors). **Shift** keeps the region square, holding **Ctrl** moves the region
while you drag it, the **arrow keys** move the cursor one pixel (Shift: ten;
hold one to keep going) to place each corner exactly, and a plain **click** takes the window under the cursor
(highlighted as you move; the part of it on that monitor), or the whole
monitor if there's no window there. **Right-click** / **Esc** cancels (in the
middle of a drag, just that drag; right-clicking an annotation deletes it).
A shutter sound plays on capture. The result is saved as a PNG and copied to
the clipboard.

Pressing the hotkey again during a capture freezes the screen again, overlay
and toolbar included, so the capture UI itself can be captured.

## Annotating

As soon as the screen freezes, a toolbar appears at the top of the monitor
you're on. Every capture starts with the Region tool; pick another tool to
draw on the frozen screen first, then switch back to Region (`S`) and drag the
region; the screenshot includes your annotations.

| Tool | Key | |
|------|-----|-|
| Region | `S` | the default: drag to capture |
| Pen | `P` or `F` | freehand; drag a stroke to move it |
| Line | `L` | Shift snaps to 45°; drag its handles to curve it through them (1 to 5, set in its settings), or the line itself to move it |
| Arrow | `A` | Shift snaps to 45°; one head or two, pointed where you let go or where you started; drag its handles to curve it through them (1 to 5, set in its settings, shared with lines), or the arrow itself to move it |
| Text | `T` | click and type, or drag out a box first and the text wraps to its width; **Enter** finishes, **Shift+Enter** starts a new line, **Ctrl+V** pastes. Its settings pick the font (any installed one, with a search), the size and whether it has an outline; they and the colour apply as you type. Drag text to move it, click it to change it |
| Step | `N` | click to place numbered markers 1, 2, 3…; drag its node out to point a step at something. Its settings set the circle size, the number size and a border |
| Box | `R` | Shift makes a square |
| Ellipse | `E` | Shift makes a circle |
| Highlighter | `H` | marker, drawn freehand, straight (Shift snaps to 45°) or as a filled box (Shift makes a square), with realistic ink (light areas take the colour, dark ones stay dark) or a see-through tint, chosen in its settings; drag a stroke or box to move it. It has a colour of its own (yellow at first): choosing one while it's the tool doesn't change the other tools' |
| Blur | `B` | blurs the dragged area |
| Pixelate | `X` | pixelates the dragged area; its settings pick the block size and whether blocks are the average of what's behind or *Secure* (those averages shuffled between the blocks, with a little noise) |
| Image redaction | `I` | covers the dragged area with an image chosen in Settings (stretched to fit, or cropped to keep its proportions); black boxes if none is set, or while it can't be loaded |
| Smart eraser | `D` | drag a box filled with the colour under where you start (hold Ctrl to move it) |
| Clip | `C` | drag over part of the screen to copy it, then drag the copy to move it, or one of its corners to make it bigger or smaller (it keeps its proportions; Shift stretches it); with a drop shadow unless it's turned off in its settings |

Plus 8 colours (or any, from the picker under them), 3 sizes and undo/redo (`Ctrl+Z` / `Ctrl+Y`). The colour, size and each tool's settings are kept for the next capture, and the next time snapr starts. **Enter** / ✓ (or **Ctrl+S**)
saves the whole monitor under the cursor, **Ctrl+C** copies it to the clipboard
without saving a file. Turn off *Show the annotation toolbar* in settings for a
plain region capture.

## Main window

Open it from the tray (left-click, or *Recent screenshots…*). What a left-click
on the tray icon does can be changed under *Settings → General → Tray icon →
Clicking it*: open snapr, show the menu (not on Linux), capture or record a region, or start one
of the tools. *Double-clicking it*, below, can do one of those too (not show
the menu); it does nothing unless set, since while it's set a single click
waits a moment (a quarter-second, or half your system's double-click time if
that's longer) to be sure a second isn't coming. A right-click (or Control-click on macOS) always shows the menu. The bar on the left has *Capture*, *Recent*,
*Tools*, *Stats* and, at the bottom, *Open screenshots folder* and *Settings*.
The arrow under *Capture* opens a menu: *Region*, *Last region*, a *Window*
or *Display*, *Fullscreen*, or *Record region…*.

- **Recent** shows a large preview of the selected screenshot (the newest by
  default) with *Open*, *Copy*, *Pin*, *Copy link* (once uploaded), *Show in
  folder* and *Delete* (to the Recycle Bin), and a grid of earlier ones: click
  to preview, double-click to open, right-click for the same actions, or drag
  one out into another app. With several Ctrl- or Shift-clicked, *Copy link*
  copies all of their links, one per line. Files dropped on the window are
  uploaded. Saved screenshots are remembered in `history.txt` next to the
  settings. So that the grid shows at once, snapr keeps a small picture of
  each (352 × 224 at most) in `snapr/thumbnails` in your cache folder
  (`%LOCALAPPDATA%` on Windows, `~/Library/Caches` on macOS, `~/.cache` on
  Linux), 64 MB of them at most. A picture goes when its file is deleted from
  Recent or leaves the list, or when the page finds the file is gone; *Clear
  recent* deletes them all.
- **Upload the clipboard** (in the tray's *Tools* menu, or give it a hotkey
  under *Settings → Hotkeys → Tool hotkeys*) uploads what's on the clipboard
  to the ticked destinations: files copied in a file manager as they are, an
  image as a screenshot (saved first, if screenshots are saved, and shown in
  Recent), or text as a `.txt` file. With nothing saved to keep the link in
  Recent, the link is copied even if *Copy the link to the clipboard* is off.
- **Combine images** on the Recent page: drag one screenshot onto another and
  drop it on *Horizontal* or *Vertical*, or Ctrl-click several (they're
  numbered and combined in the order you click them; Shift-click picks every
  one up to the clicked one; Esc clears the selection)
  and right-click one for *Combine horizontally / vertically*. The
  result is a new screenshot, saved, copied and uploaded like a capture.
  Smaller images are centred, and the space around them is filled with the
  most common colour along their own edge.
- **Tools** holds capture-related utilities, one tab each:
  - **QR code**: *Scan region…* freezes the screen; drag a region around a
    code (or click to search a whole window) and the text of every code found
    is shown with *Copy* and, for links, *Open link*. Tiny and light-on-dark
    codes work too. Below that, type text to make a QR code, then *Copy
    image* or *Save as…* a PNG.
  - **Colour picker**: *Pick colour…* freezes the screen (undimmed) with a
    magnifier beside the cursor; click a pixel (or press **Enter**) to copy
    it, as chosen under *Copy as*: `#3D9BFF`, `3D9BFF`, `rgb(61, 155, 255)`,
    `61, 155, 255` or `hsl(211, 100%, 62%)`. Picked with a hotkey or from the
    tray, it's just copied (with a sound) unless *Open this tab after picking*
    is ticked. Arrow keys move the pointer one pixel (Shift: ten); scrolling
    resizes the magnifier, or zooms it (see *Scrolling the magnifier*). The
    colour is shown with its name (the closest from
    [Name that Color](https://chir.ag/projects/ntc/)'s list, also shown in the
    magnifier), as HEX, `rgb()` and `hsl()`, each with *Copy*, and recent
    picks are kept as swatches while the window is open.
  - **Pin to screen**: *Pin region…* freezes the screen; drag a region (or
    click a window) and it's pinned right where it was, in a borderless
    window that stays on top of everything. *Pin from clipboard* and
    *Pin image file…* pin other images (in the middle of the screen, shrunk
    to fit), and *Pin* on the Recent page (or *Pin to screen* in a
    screenshot's right-click menu) pins a saved screenshot. Drag a pin to
    move it; scroll, `+` / `-`, or drag a corner to make it bigger or smaller
    (it keeps its shape and stops at 100% on the way past); double-click or
    `0` returns it to its real size. Pins start on top of every other
    window; `T` or the pin button switches that off (it then shows in the
    taskbar so it can be found again) and back on. Hovering shows the zoom
    level and buttons for on top, *Copy* and *Close*; **Ctrl+C** copies
    it, **Ctrl+S** saves it as a PNG, and **right-click** / **Esc** closes
    it. *Close all* on the tab closes every
    pin.

  Any tool can have global hotkeys that run it straight away, from any app:
  add them under *Settings → Hotkeys → Tool hotkeys* (pick the tool, press
  *Record*, type the combination), or with *Add a hotkey…* on the
  tool's tab. A tool can have more than one, and *Remove* deletes one.
- **Stats** counts captures: screenshots vs recordings; today, this week
  against the same days last week, your streak of days in a row and your
  busiest day; a square for each
  day of the last year shaded by how many were taken (or of any year, or every
  year at once, from the menu beside it), charts by time of day
  (all captures, or just screenshots or recordings) and day of the week, plus
  *Tool use* (QR scans, codes read, colours picked, images pinned). It's kept
  in `stats.toml` next to the settings.
- **First-time setup** greets you on first run: where screenshots are saved,
  whether snapr starts when you sign in (Windows and Linux), whether to put
  a shortcut to it on the desktop (Windows), whether it plays sounds and, on
  Windows, whether to move it to your Programs folder. *Skip
  setup* keeps the defaults; everything can be changed later in Settings,
  and *Run setup again* in Settings › General goes back through it.
- **Settings** opens by itself whenever something needs attention (e.g. the
  hotkey couldn't be registered).

Launching snapr again while it's running opens the running instance's window
(Windows and Linux).

Touchscreens work in the capture overlay, pins and the corner preview: the
first finger acts as the mouse.

## Destinations

The *Destinations* tab of Settings sets where each screenshot goes: **Save to folder**,
**Copy to clipboard** (a recording goes on as the file, to paste into a folder or chat), and any number of uploads:
**S3-compatible storage** (Cloudflare R2, Amazon S3, MinIO, Backblaze B2,
Wasabi, ...) and **Pomf file hosts**. *+ Add destination* lists the kinds
snapr can upload to, with a search box that also knows the providers' names:
Enter adds the first match, the arrow keys pick another, and Esc clears the
search, then goes back. Pick **S3-compatible storage**, fill in the endpoint
(for R2, `https://<account>.r2.cloudflarestorage.com`, region `auto`), bucket
and keys, and press **Test** to upload and delete a tiny
file. **Test upload** sends snapr's icon to every ticked destination, named
as a screenshot would be, and shows its link; that file stays. The object
key uses the same placeholders as file names (default `%y-%mo/%rna{10}.png`); **Public URL** is the base for links, e.g. an
`https://pub-....r2.dev` address or your own domain. After an upload the link
is copied to the clipboard (optional) and the Recent page gets a *Copy link*
button. With more than one destination ticked, *Link from* picks whose link
that is (or, if it fails, the first that works); by default it's whichever
finishes first. With more than one destination, drag one by its handle to
reorder them. Right-click an uploaded screenshot there and choose *Delete remotely* to
remove the uploaded copy (the local file is kept); *Clear recent* empties the
list without deleting any files.

Files dropped on the window, or sent with *Upload with Snapr*, go a few at a
time to each destination. Until its turn comes a file has to stay where it
is. The uploads panel lists those waiting, to cancel one by one or all at
once. Screenshots taken meanwhile don't wait for them.

Picking **Pomf file host** there adds a [Pomf](https://github.com/pomf/pomf)-compatible
file host instead (version 1 of its API: pomf.lain.la, uguu.se, qu.ax, ...).
Give it the host's upload address, e.g. `https://pomf.lain.la/upload.php`;
there are no keys. Most hosts pick the file's name and link themselves (set
**Public URL** to put links under a domain of your own). Pomf can't delete uploads,
so **Test** uploads snapr's icon and leaves it there, and those screenshots
don't offer *Delete remotely*.

Secret access keys are kept in the system credential store (Windows Credential
Manager, macOS Keychain, Secret Service on Linux), never in `config.toml`.
Requests are signed with AWS Signature V4.

On a Linux computer nobody signs in to at its screen, such as a server you
reach over SSH, there's usually no Secret Service, or it's locked. `snapr
upload` can take the key from a file there instead:
`~/.config/snapr/keys/upload-s3-<id>`, where `<id>` is the destination's from
`snapr upload --list`. Only your user may have access to it (`chmod 600`), or
it's refused. The key in it isn't encrypted, so use one that can only reach
that bucket. If the file is there it's used rather than the Secret Service.

### Turning uploads off

An administrator can turn uploading off for everyone, as with ShareX's
`DisableUpload`. Screenshots are still saved and copied, uploads (including
*Test* and dropped files) are refused, and the Destinations page says why and
greys its upload settings out. Any one of these does it, read when snapr starts:

- a `DisableUpload` value under `HKEY_LOCAL_MACHINE\SOFTWARE\Policies\snapr` or
  `HKEY_LOCAL_MACHINE\SOFTWARE\snapr` (or the same keys in `HKEY_CURRENT_USER`),
  a `REG_DWORD` of `1` (or a `REG_SZ` such as `true`), e.g. by Group Policy
  Preferences or
  `reg add HKLM\SOFTWARE\Policies\snapr /v DisableUpload /t REG_DWORD /d 1 /f`;
- the environment variable `SNAPR_DISABLE_UPLOAD=1` (on any platform).

None of them can turn uploading back on once another has turned it off, so a
user can't override the machine-wide key with their own.

## Settings

Changes on the Settings pages save as you make them (once a change is valid).
Settings are stored in `<config dir>/snapr/config.toml`
(`%APPDATA%\snapr` on Windows, `~/Library/Application Support/snapr` on macOS,
`~/.config/snapr` on Linux). Set `SNAPR_CONFIG_DIR` to use another folder, e.g.
for a portable copy or a second, independent instance; its upload keys are
kept apart from the usual copy's in the credential store too, so they're
entered again there, and Recent's small pictures are in that folder's
`thumbnails`. Such a copy also leaves the usual one's start-at-sign-in
entry, shortcuts, *Upload with Snapr* menu item and Settings > Apps listing
alone when it starts; turning one of those on in its settings points that one
at it. Files are saved by
writing a new copy and swapping it in, so a crash mid-save leaves the old one
intact. If `config.toml` can't be read, snapr starts with the defaults and
keeps the unreadable file as `config.toml.broken` (or `config.toml.2.broken`
and so on, so as not to replace an earlier one); while it can't be copied
either (say, another program has it locked), changes aren't saved over it.
The same goes for `history.txt`, `stats.toml` and `tools.toml` beside it.

To move them to another computer, use *Export…* beside *Move to another
computer* on the General tab and *Import…* there on the other one. The file holds the settings and the
capture tools' (colour, size, font and so on); upload secret keys go in only if
*Include upload secret keys* is ticked, as plain text. Importing replaces the
settings once you confirm. Paths that don't exist on the new computer (save
folder, redaction image, FFmpeg) are reset, and S3 destinations with no secret
key are turned off until one is entered.

| Setting            | Default                  |
|--------------------|--------------------------|
| Capture hotkey     | `Alt + Shift + KeyS` (or press *Record* and type a combination) |
| Record hotkey      | `Alt + Shift + KeyV`: record a region, or stop the recording |
| Save folder        | `<Pictures>/snapr`       |
| Sub-folder         | `%y-%mo` (e.g. `2026-10`) |
| File name          | `%rna{10}` (+ `.png`)    |
| Copy to clipboard  | on                       |
| Theme              | *System*: light or dark as the system is, changing when it does; or always *Light* or *Dark*. Every snapr window follows it: the main window, the capture toolbar, the recording bar, pins and the corner preview |
| Annotation toolbar | on                       |
| Play sounds        | on (sounds are synthesized in code, no audio assets) |
| Sound volume       | 100% (dragging the slider plays the chime when you let go) |
| Corner preview     | on: click opens the link (or image), middle-click copies, right-click closes |
| Overlay frame rate | match monitor (vsync), or a custom limit |
| Beside the crosshair | off; any of *Position* (screen X/Y), *Colour* (hex and RGB) and *Magnifier*, shown next to the cursor while selecting a region |
| Scrolling the magnifier | *Resizes it*: bigger, or smaller until it's hidden; or *Zooms it*: fewer, bigger pixels, or more, smaller ones |
| Check for updates automatically | on; on the *About* tab (see [Updates](#updates)) |
| Start when you sign in | Windows and Linux; off. On Windows it can also be turned off in Task Manager's *Startup apps*; on Linux it's `~/.config/autostart/snapr.desktop`, which the desktop's own startup settings (e.g. GNOME Settings' *Apps* › *Autostart*) also turn on and off, and snapr's switch follows them |
| Show snapr in the Start menu | Windows; on. A shortcut to snapr's file in your Start menu's programs, `%APPDATA%\Microsoft\Windows\Start Menu\Programs\snapr.lnk`, pointed at the file again each time snapr starts in case it was moved. Turning it off removes the shortcut |
| Put a shortcut to snapr on the desktop | Windows; off. `snapr.lnk` on your desktop (the one OneDrive keeps, if it does), pointed at snapr's file again each time snapr starts in case it was moved. Deleting it from the desktop turns this off; first-time setup asks |
| Install snapr in your Programs folder | Windows; says *Installed* once snapr is there. Otherwise *Move it there* copies snapr to `%LOCALAPPDATA%\Programs\snapr` and starts it again from there, removing the copy it was run from; no administrator rights needed. First-time setup asks the same |

## Naming templates

Templates use ShareX's syntax. Random tokens repeat with `{n}`, e.g. `%rna{10}`.

| Token | Value |
|-------|-------|
| `%rna` | random base56 character (alphanumerics without 0/O/o, 1/I/l) |
| `%ra` / `%rn` / `%rx` | random alphanumeric / digit / hex character |
| `%guid` | GUID |
| `%i`, `%i{4}` | counter that goes up with each screenshot, optionally zero-padded |
| `%y` `%yy` `%mo` `%mon` `%mon2` `%d` | year, 2-digit year, month, month name, short month name, day |
| `%h` `%mi` `%s` `%ms` `%pm` | hour (12-hour when `%pm` is present), minute, second, millisecond, AM/PM |
| `%w` `%w2` `%wy` `%unix` | weekday, short weekday, week of year, Unix timestamp |
| `%pn` `%t` | process and title of the window focused when the hotkey was pressed |
| `%width` `%height` | image size |
| `%un` `%cn` | user and computer name |

Unknown `%` tokens are kept as text. Old `{random}`-style templates in
`config.toml` are converted when it loads.

`/` in a sub-folder or object key template creates nested folders (in a file
name it becomes `_`), e.g. sub-folder `%pn/%y/%mo`
gives `chrome/2026/10/k3M9x2P7qa.png`. Substituted values are sanitized and
can't escape the base folder, and existing files are never overwritten.

## Screen recordings

Recordings are saved next to your screenshots as **MP4** (H.264 + AAC; plays
everywhere) or, on Windows and Linux, **WebM** (VP9 + Opus; smaller, plays in
browsers), picked under *Settings → Recording*. Windows and macOS
use the system's own encoders; WebM on Windows needs the VP9 Video
Extensions (installed with Windows 10/11).

A region can span several monitors, like a screenshot can; anything in it
that isn't on a monitor (a gap in an uneven layout) comes out black.

On Windows, the screen capture carries on through things that interrupt it: a
UAC prompt, Ctrl+Alt+Del, locking the PC, a resolution or HDR change, or a game
going fullscreen. The video holds the last picture until the screen can be
captured again. It only stops if the monitor is unplugged, or becomes too
small for the region, for more than 10 seconds.

While recording, a dashed border surrounds the region, with a bar below it
(timer, *Stop*, *Pause*, *Restart*, *Abort*). The border is red while the
encoder starts (FFmpeg or the graphics card can take a second), green once
it's recording, and amber while paused. The timer starts when it turns green.

If [FFmpeg](https://ffmpeg.org) is installed, *Encoder: FFmpeg* (Windows and
macOS) records MP4 with x264 and (on Windows) WebM with libvpx instead.
They're sharper for the file size, especially on text, but use more CPU.
FFmpeg isn't bundled; snapr finds it on `PATH`, or use the path set in
Settings, where **Test** checks that it runs and which encoders it has (an
FFmpeg without x264 uses another H.264 encoder, less sharp). Without it,
recordings use the system's encoder and say so. AV1 and HDR recordings
are still made by the graphics card.

With FFmpeg in use, Settings also has x264's *Preset* (default `veryfast`)
and *Quality* (CRF, default 23) for MP4, libvpx's *Speed* (default 8) and
*Quality* (CRF, default 32, capped at the usual bit rate) for WebM, and
*Extra arguments* added after snapr's own, so they override them (e.g.
`-tune stillimage`).

On Windows, **MP4 (AV1)** is sharper for the same file size: AV1 + AAC,
encoded by the graphics card (NVIDIA RTX 40, AMD RX 7000, Intel Arc or
newer; without one it records H.264 and says so). It plays in browsers,
Discord and Windows' own apps (with the free AV1 Video Extension), but not
on older devices. An HDR display is still recorded as HDR10 HEVC.

**HDR displays (Windows):** screenshots of a display in HDR mode are captured
in full range and mapped to SDR, with your *SDR content brightness* as white,
so they look like the screen. Recordings of an HDR display are HDR10 MP4s
(10-bit HEVC, made by the graphics card; they start about a second late
while it gets ready). Turn off *Record in HDR when the display is in HDR
mode* for SDR recordings instead. WebM recordings, and a region spanning more
than one display, are recorded in SDR.

## Updates

snapr looks for a new release on GitHub every 12 hours, counted from the
last check even across restarts (kept in `update-checked` next to the
settings): starting snapr again doesn't check again, and a check that
couldn't reach GitHub is tried again an hour later. When there is one, it
downloads this platform's build, checks it against the release's
`SHA256SUMS`, and puts it in place of the program file; the running copy
carries on, and the new version runs from the next start. The arrow button
above the folder button at the bottom of the icon bar checks when clicked
(it spins while it does); once there's a new version it turns blue, and its
menu has *Restart now* and the release notes (when snapr can't install the
release itself, it links to the release instead). The *About* tab has
*Check for updates automatically* (on) and *Check for updates*, which works
either way. Pre-releases aren't offered, and development (debug) builds only
check when asked, and say what's available without installing it. The Linux
.deb checks as usual but also only says what's available: it's updated by
installing the newer .deb.

The program has to be able to replace its own file: a copy installed
somewhere only an administrator can write to (e.g. `C:\Program Files`)
reports *Couldn't update* instead. On macOS, move snapr to Applications
first: opened straight from the disk image or Downloads, it can't update
itself.

## Command line

```
snapr --once       # capture immediately with the saved settings, then exit
snapr --record     # pick a region to record; exits once it's saved (stop it on the bar)
snapr --settings   # open the settings window on start
snapr --uninstall  # Windows: uninstall, as Settings › Apps does
snapr --help       # these options
snapr upload shot.png log.txt         # upload files, print a link for each
snapr upload -d "My R2" shot.png      # to a particular destination (--destination)
snapr upload -n docs/latest shot.png  # as docs/latest.png rather than by the key template (--name)
snapr upload -n docs/latest -f shot.png  # ...replacing the one already there (--force)
snapr upload --clipboard              # what's on the clipboard: copied files, an image or text (-c)
snapr upload --list                   # the destinations, and which is the default (-l)
```

`snapr upload` is for scripts and AI agents: it uploads to a destination from
*Destinations* using the key in the credential store (or [on Linux, a
file](#destinations)), so neither needs the key itself. Each file goes to the
*Link from* destination if it's ticked (or else the first ticked one) unless `-d` names another, by name or id, ticked
or not. Files are named by the destination's *Object key* (or *File name*)
template, unless `-n` gives one file a name of its own: `/` in it makes
folders, and the file's extension is added if it has none. Pomf hosts are
sent that name too, though most choose their own. A file already in the
bucket under the same name is left alone and reported as an error, unless
`-f` says to replace it (Pomf hosts never replace anything). Links go to stdout, one per line in the order given; errors go to
stderr, and the exit status is 1 if any file failed (2 for a mistake in the
command). Files are added to Recent, as dropped
files are. `-c` uploads the clipboard, after any files given, as *Upload the
clipboard* does: an image is saved first if screenshots are saved, and text
goes as a `.txt` file. It works while snapr is running in the tray. On Windows snapr is a
windowed app, which PowerShell doesn't wait for unless its output is piped:
use `snapr upload shot.png | Out-String` there (Git Bash and cmd scripts
that capture the output wait anyway).

## Platform notes

- **Windows**: download `snapr-windows-x86_64.exe` (or
  `snapr-windows-aarch64.exe` for Windows on ARM). It works out of the box,
  from wherever it was downloaded, though
  first-time setup offers to move it to your Programs folder
  (`%LOCALAPPDATA%\Programs\snapr`) without needing an administrator.
  Either way it lists itself in *Settings › Apps*, pointed at its file again
  each time it starts. *Uninstall* there (or `snapr --uninstall`) quits it,
  takes it out of the Start menu, the desktop and startup, asks whether to delete its
  settings, recent captures and saved upload keys, and deletes Recent's small
  pictures and the program
  (and its Programs folder); your screenshots stay where they are.
- **macOS**: open `snapr-macos-aarch64.dmg` and drag snapr to Applications.
  It isn't notarised, so the first time macOS won't open it: choose *Open
  Anyway* under System Settings → Privacy & Security. Grant *Screen & System
  Audio Recording* (capture) and *Device Control and Data Access* (global
  hotkey; called *Accessibility* before macOS 27) permissions. The tray icon
  lives in the menu bar.
- **Linux**: on Debian and Ubuntu, install `snapr-linux-x86_64.deb` (`sudo
  apt install ./snapr-linux-x86_64.deb`; it needs Ubuntu 24.04, Debian 13 or
  newer), which puts snapr in the app menu with a *Capture* action. snapr
  then tells you when there's a newer .deb rather than updating itself.
  Elsewhere, run the bare `snapr-linux-x86_64` (`chmod +x` it first). The
  tray uses StatusNotifierItem (KDE and most desktops; GNOME needs the
  AppIndicator extension, which Ubuntu has). Without a tray the settings
  window is shown instead. On Wayland, global hotkeys go through the
  desktop's global shortcuts portal (GNOME 48 or later, KDE Plasma), so they
  also work over remote desktop. The desktop keeps their keys: it asks for
  them the first time, and after that they're changed in its settings
  (GNOME: Settings → Apps → snapr → Global Shortcuts; *Open system
  settings…* on snapr's Hotkeys tab goes there). The portal knows snapr by
  its `snapr.desktop`, which the .deb installs; for the bare binary, copy
  [`assets/linux/snapr.desktop`](../assets/linux/snapr.desktop) to
  `~/.local/share/applications/`. Hyprland's portal leaves the keys to its
  config, so there snapr binds them itself (`global, snapr:capture` and so
  on) to the keys set in snapr, again after each config reload, and unbinds
  them when it quits. Keys Hyprland already binds to something else are left
  alone, and snapr says so. Without the portal they need the user in the
  `input` group, or bind `snapr --once` and `snapr --record` to compositor
  shortcuts. On wlroots compositors (Wayfire, Sway, river, labwc) snapr
  asks the compositor which window is focused, for naming, and records
  through its screencopy, without the ScreenCast portal. Its windows go by
  the app id (X11: class) `snapr`, for window rules such as leaving the
  capture overlay unanimated. GNOME also
  asks before snapr can take screenshots, but only while snapr's window is
  focused, so until it's allowed snapr opens its window with an **Allow
  screenshots** button. Screen recording and video previews need
  [FFmpeg](https://ffmpeg.org) (on `PATH`, or set its path in Settings; apt
  installs it with the .deb, which recommends it); Windows and macOS encode and play videos with the
  system's own codecs.

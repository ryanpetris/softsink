# Using Softsink

Softsink turns your computer, phone, or tablet into a low-latency monitor for USB (UVC) capture cards on Linux, Windows, macOS, and Android.

## Contents

- [Capture Sources and Modes](#capture-sources-and-modes)
- [Layouts and Window Controls](#layouts-and-window-controls)
- [Scaling, Zoom, and Pan](#scaling-zoom-and-pan)
- [Rotation and Flipping](#rotation-and-flipping)
- [Copying a Frame](#copying-a-frame)
- [Audio Passthrough](#audio-passthrough)
- [Keeping the Screen Awake](#keeping-the-screen-awake)
- [Performance Stats Overlay](#performance-stats-overlay)
- [Keyboard Shortcuts](#keyboard-shortcuts)
- [Configuration File](#configuration-file)

## Capture Sources and Modes

When you open Softsink, it automatically looks for connected USB capture cards and starts the last source you used (or the first card it finds).

- **Switching sources**: Open the **Source** menu in the header bar (or the **Source** section in the side panel). Opening it also rescans immediately if you just plugged in a new card.
- **Supported video formats**: Softsink supports **MJPEG**, **YUYV**, and **NV12** capture modes. (On macOS, available modes appear as **YUYV** or **NV12**.)
- **Automatic mode selection**: When you connect a capture card for the first time, Softsink automatically chooses a high-quality widescreen mode:
  1. First, it looks for **16:9** modes at **1920x1080 or higher**.
  2. If none exist, it looks for **16:10** modes at **1920x1200 or higher**.
  3. Otherwise, it considers all modes the card offers.

  Within that group, Softsink chooses the highest frame rate, breaks ties by highest resolution, and prefers uncompressed **YUYV** or **NV12** over **MJPEG**. If the chosen mode fails to start, Softsink automatically tries the next best mode.
- **Choosing a mode manually**: Open **Mode** to pick a specific resolution, format, and frame rate. Softsink remembers your choice for each capture card and reuses it whenever that card is connected. If a saved mode stops working while the card is still plugged in, Softsink falls back to automatic selection.
- **Automatic recovery and status messages**:
  - **No Signal**: Shown when no capture card is connected or ready. Softsink automatically checks for devices every second and starts streaming as soon as one is available.
  - **Camera Access Is Off** (macOS): Shown if macOS camera permission is disabled for Softsink. See the [macOS installation guide](installation.md#macos-permissions) to re-enable it.
  - **Cannot Decode Video**: Shown over the last good frame if an MJPEG stream cannot be decoded for about a second; the message clears automatically once valid video resumes.
  - If an active capture card is unplugged or encounters an error, Softsink automatically retries it if it is still connected, or switches to another connected card. If a capture card starts streaming but sends no picture yet, the window stays selected on a black screen until video arrives.

## Layouts and Window Controls

### Linux and Windows

Softsink uses a clean, borderless window (minimum size 640x360). When the window is not maximized or fullscreen, drag any edge or corner to resize it.

You can switch between two layouts at any time:

- **Framed** (default): Shows a compact header bar across the top of the window.
  - **Left side**: Five icon menus—**Source** (arrow into square), **Mode** (square wave), **Scale** (resize outline), **Orientation** (rotating rectangle), and **Options** (gear)—followed by the mute button and volume slider when the card has audio. **Mode** and **Orientation** are disabled while no source is active. **Options** stays open while you click its toggles so you can change multiple settings at once.
  - **Right side**: Copy frame button, **Immersive** layout toggle, Fullscreen toggle, and Minimize, Maximize, and Close buttons.
  - **Window actions**: Drag empty space on the header bar to move the window, double-click it to maximize or restore, or right-click it to open the system window menu.
- **Immersive**: Hides the header bar so video fills the entire window edge to edge (fullscreen always uses this layout).
  - Move the pointer or press `Tab` to reveal a floating bottom bar with buttons for the **Side Panel**, **Copy Frame**, switching back to **Framed** layout (which also exits fullscreen), **Fullscreen**, and **Close**.
  - The side panel holds **Source**, **Mode**, **Scale**, **Orientation**, **Audio** (when available), and **Options**. Close it with the side-panel button, `Esc`, or by clicking outside the panel and bar.
  - The floating bar and mouse cursor automatically hide after 2 seconds of inactivity unless the pointer is over the controls, a control has keyboard focus, or the side panel is open.
  - To move an Immersive window on Linux, use your desktop's window-move shortcut (such as `Super+drag` on GNOME). On Windows, switch to **Framed** layout and drag the header bar.

### macOS

Softsink uses the standard macOS window frame with an integrated header bar (minimum size 640x360):

- The standard macOS close, minimize, and zoom buttons appear on the left, followed by the five icon menus and audio controls; the copy and fullscreen buttons sit on the right.
- Drag empty space in the header bar to move the window. Double-clicking empty space follows your macOS **Double-click a window's title bar to** setting (**Fill**, **Zoom**, **Minimize**, or **Do Nothing**).
- Entering fullscreen (`F11` or the fullscreen button) switches to the auto-hiding floating bottom bar (with **Side Panel**, **Copy Frame**, **Exit Fullscreen**, and **Close**) and slide-out side panel. Moving the pointer to the top edge of the screen reveals the standard macOS title and menu bar.

### Android

Softsink always runs fullscreen with the Android status and navigation bars hidden:

- Tap anywhere on the video to reveal the floating bottom bar, which provides the **Side Panel** and **Copy Frame** buttons.
- All controls (**Source**, **Mode**, **Scale**, **Orientation**, **Audio**, and **Options**) live in the side panel. Close the panel with its bar button, the **Back** button/gesture, or by tapping outside the panel and bar.
- When the side panel is closed, the bottom bar hides automatically after 2 seconds of inactivity, and pressing **Back** exits Softsink.
- Video capture and audio pause automatically whenever Softsink goes into the background and resume when you return.

## Scaling, Zoom, and Pan

Choose how video fits the window from the **Scale** menu (or the **Scale** section in the side panel):

| Mode | Behavior | Zoom | Pan |
| --- | --- | --- | --- |
| **Fit** (default) | Fits the entire picture inside the window, adding black bars if aspect ratios differ | Smooth, 100%–800% | When zoomed past the window edge |
| **Fill** | Fills the entire window, cropping any overflow | Smooth, 100%–800% | Along any cropped edge |
| **Stretch** | Stretches width and height independently to fill the window | No | No |
| **Integer** | Scales by the largest whole-number multiple (1x, 2x, 3x, ...) that fits, or shows 1x cropped if the video is larger than the window | Whole-number steps, up to 8x the base multiple | Along any overflowing edge |
| **1:1** | Maps each video pixel to one physical display pixel | No | Along any overflowing edge |

### Zooming and Panning Controls

- **Desktop**: Scroll with the mouse wheel or touchpad over the video to zoom toward the pointer, use the [keyboard shortcuts](#keyboard-shortcuts) to zoom around the center, and click and drag the video to pan.
- **Android**: Pinch with two fingers to zoom, and drag with one finger to pan whenever the picture extends past the screen edge.

Panning always stops at the edges of the video.

### Resetting and Resizing

- While zoomed in, the **Scale** menu shows your current zoom level (for example, **Fill 250%** or **Integer 3x**) along with a **Reset Zoom** button. You can also press `Ctrl+0` (`Cmd+0` on macOS) to reset zoom and pan.
- Switching scaling mode, capture source, capture mode, or orientation resets zoom and pan; automatic stream recovery on the same source and mode keeps your view. Zoom and pan are not saved when you quit.
- When you resize the window, **Fit** and **Fill** keep your relative zoom percentage, while **Integer** keeps its exact whole-number multiple (unless the window grows large enough to fit an even larger whole multiple).

## Rotation and Flipping

Open **Orientation** in the header bar or side panel to:

- Rotate the video **0°**, **90°**, **180°**, or **270°** clockwise.
- Toggle **Flip Horizontal** (mirror left/right) and **Flip Vertical** (flip top/bottom). Flips can be combined and are applied after rotation.

Softsink remembers orientation settings separately for each capture card.

## Copying a Frame

Click the **Copy** button (or press `Ctrl+C`, or `Cmd+C` on macOS) to copy the current video frame to your clipboard as an image:

- The copied image is saved at the capture card's full resolution with your rotation and flip settings applied (width and height are swapped at 90° and 270°).
- UI controls, scaling, zoom, pan, and black bars are excluded.
- The copy button is disabled when no video is playing. Once copied, the button briefly displays a checkmark (and reveals the floating bottom bar if it was hidden).
- **Linux note**: Copying requires a Wayland desktop. You can switch to another window and paste right away even while large frames finish encoding, as long as Softsink remains open until you paste.

## Audio Passthrough

Audio passthrough is enabled automatically whenever your capture card has a paired audio input. Softsink plays the card's audio to your default output device and continuously keeps it in sync with low latency (roughly 10 ms of buffering). Audio starts and stops automatically with the video stream.

### Mute Playback on Connect

By default, **Mute Playback on Connect** is turned on under **Options**. Whenever you open Softsink, switch capture cards, recover from **No Signal**, or return from the background on Android, audio starts muted inside Softsink so you are not surprised by sudden loud sound.

- Click the speaker button to unmute at the shown volume, or move the volume slider to unmute at the new level.
- Connecting never alters your capture card's system or hardware recording volume.
- Turn off **Mute Playback on Connect** under **Options** if you want audio to play immediately whenever a source connects.

### Volume and Mute Controls

Mute and volume changes take effect immediately, and dragging the volume slider automatically unmutes.

- **Default behavior (input control)**: When available, Softsink controls the capture card's own audio input level and mute—matching your system sound settings on Windows, macOS, and Linux (when the card's active audio profile exposes an input control; for example, not under a PipeWire pro-audio profile), or the card's hardware volume and mute over USB on Android. Softsink preserves your existing input level and left/right channel balance, silences playback completely at 0%, and stays in sync if you change the level in system settings.
- **Software fallback & Force Software Volume**: If a card does not expose a controllable input level or mute, Softsink automatically adjusts its own playback volume instead. You can also turn on **Force Software Volume** under **Options** at any time to make Softsink's slider and mute button affect **only Softsink's own playback**—leaving system and hardware recording levels untouched (helpful if another app, such as OBS, is recording from the same capture card).

### Android USB Audio

On Android, Softsink reads audio directly from the capture card over USB alongside the video, so no microphone permission is needed:

- While Softsink is in the foreground, other apps cannot use that capture card's USB audio; Softsink releases it automatically when you switch away or exit.
- If a capture card shares its USB audio interface with another active audio or MIDI device on Android, Softsink leaves that device alone so it isn't interrupted (video continues normally, though Softsink audio may be unavailable).
- If your HDMI source is silent or disconnected, Softsink stays ready and plays silence until audio arrives. Temporary USB glitches or sample-rate changes (such as switching between 48 kHz and 44.1 kHz) recover automatically.

### When Audio Is Unavailable

- If a capture card has no audio input, the audio controls are hidden.
- If a card's audio input cannot start or drops out, the speaker icon turns into a dimmed speaker with an **X** and the slider is disabled while Softsink automatically retries about once per second.

## Keeping the Screen Awake

**Keep Screen Awake** is turned on by default under **Options**. While enabled, Softsink prevents your display from dimming or sleeping for as long as Softsink is running (on Android, while Softsink is in the foreground)—even when no capture card is connected yet.

Turn off **Keep Screen Awake** under **Options** to allow normal screen blanking and display sleep.

## Performance Stats Overlay

Turn on **Show Stats** under **Options** to display a compact performance overlay in the top-left corner while video is streaming:

- **Stream summary**: Active pixel format, resolution, target frame rate, and measured presentation rate (FPS).
- **Timing table**: Average (`avg`), 99th percentile (`99%`), and maximum (`max`) times in milliseconds over the last 5 seconds (updated once per second):
  - **Latency**: Total time from capture to display. Click **Latency** (or its arrow) to expand its three stages: **Transfer**, **Decode**, and **Render**. *(On Android, transfer timing begins when Softsink receives the first USB packet for a frame, so reported transfer and total latency reflect processing from that point onward.)*
  - **Frame Time**: Time between consecutive displayed frames.
- **Audio** *(shown when the source has audio)*: Current buffer depth in milliseconds and buffer underrun count. Click **Audio** (or its arrow) to expand **Volume** and **Mute** rows showing whether each is using `system`, `hardware`, `software`, or `software (forced)`.
- **Live graphs**: Rolling 5-second plots for **Latency** and **Frame Time**. On the frame-time graph, a smooth stream sits near the middle line, while dropped frames spike toward the top.

While starting up—or whenever no new frame arrives for more than a second—values show `-` and the graphs stay blank.

## Keyboard Shortcuts

| Linux & Windows | macOS | Action |
| --- | --- | --- |
| `F11` | `F11` | Toggle fullscreen *(desktop only)* |
| `Esc` | `Esc` | Close an open menu, close the side panel, exit fullscreen, or clear keyboard focus |
| `Tab` / `Shift+Tab` | `Tab` / `Shift+Tab` | Reveal the floating bottom bar in Immersive/fullscreen mode and move focus between controls *(desktop only)* |
| Arrow keys | Arrow keys | Navigate open menus and submenus, or adjust the volume slider when focused *(desktop only)* |
| `Enter` or `Space` | `Enter` or `Space` | Activate the focused control *(desktop only)* |
| `Ctrl+C` | `Cmd+C` | Copy the current frame to the clipboard |
| `Ctrl+=` or `Ctrl++` | `Cmd+=` or `Cmd++` | Zoom in around the center of the video |
| `Ctrl+-` | `Cmd+-` | Zoom out around the center of the video |
| `Ctrl+0` | `Cmd+0` | Reset zoom and pan |

On desktop, global shortcuts continue to work even while a control has keyboard focus. On Android, `Esc`, `Ctrl+C`, `Ctrl+=`/`Ctrl++`, `Ctrl+-`, and `Ctrl+0` work with a connected hardware keyboard.

## Configuration File

Softsink saves your preferences automatically. It keeps values you set in the app or in `config.toml`, even when you change a setting back to its default. Missing settings use the defaults listed below. The file location depends on your platform.

- **Linux**: `$XDG_CONFIG_HOME/softsink/config.toml` (when `XDG_CONFIG_HOME` is an absolute path), otherwise `~/.config/softsink/config.toml`
- **Windows**: `%APPDATA%\Softsink\config.toml`
- **macOS**: `~/Library/Application Support/dev.petris.softsink/config.toml`
- **Android**: Private app storage (managed automatically by Softsink)

### Settings Reference

| Key | Default | Description |
| --- | --- | --- |
| `preferred_capture_source` | *(omitted)* | Name of the last manually selected capture source |
| `capture_mode_by_source` | `{}` | Saved capture mode per device name (`pixel`: `"mjpeg"`, `"yuyv"`, or `"nv12"`; positive `width` and `height`; `interval` with positive `numerator` and `denominator`) |
| `video_orientation_by_source` | *(omitted)* | Saved orientation per device name (`rotation`: `"0"`, `"90"`, `"180"`, or `"270"`; `flip_horizontal` and `flip_vertical` booleans) |
| `video_scale_mode` | `"fit"` | Scaling mode: `"fit"`, `"fill"`, `"stretch"`, `"integer"`, or `"native"` (`1:1`) |
| `window_layout` | `"framed"` | Window layout on Linux and Windows: `"framed"` or `"immersive"` |
| `window_size` | *(omitted)* | Saved `[width, height]` in logical pixels (recorded on exit when not maximized or fullscreen) |
| `keep_screen_awake` | `true` | Prevent screen blanking while Softsink runs |
| `stats_visible` | `false` | Show the performance stats overlay |
| `stats_latency_expanded` | `false` | Expand the Transfer/Decode/Render latency breakdown in the stats overlay |
| `stats_audio_expanded` | `false` | Expand the Volume/Mute control rows in the stats overlay |
| `audio_mute_playback_on_connect` | `true` | Start audio muted in Softsink when opening or switching sources |
| `audio_software_controls_only` | `false` | Always use Softsink's own playback volume and mute instead of system or hardware controls |
| `audio_software_muted` | `false` | Saved software mute state (used when software controls are active) |
| `audio_software_volume` | `1.0` | Saved software playback volume from `0.0` to `1.0` (used when software controls are active) |

### Invalid or Corrupted Configuration

- Missing or unrecognized keys and invalid individual values safely fall back to their defaults without affecting other valid settings.
- If `config.toml` has a TOML syntax error, Softsink displays a **Could Not Read config.toml** prompt before connecting to any device so your file is not silently overwritten:
  - Choose **Quit** (or close the window, or press **Back** on Android) to exit and keep the file untouched so you can fix it.
  - Choose **Continue with Defaults** to run with default settings; the file will be replaced the next time Softsink saves settings (including when saving the window size on exit).

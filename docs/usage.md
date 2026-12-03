# Using Softsink

Softsink displays live video and plays audio from UVC capture cards on Linux, Windows, macOS, and Android.

## Capture Sources and Modes

On startup, Softsink scans for capture devices (`/dev/video*` `uvcvideo` devices on Linux, Media Foundation video capture devices on Windows, USB cameras via AVFoundation on macOS, and USB video-class devices directly on Android) and opens the last source you selected, or the first device it finds. If no source is available or none starts, the window shows **No Signal** (or **Camera Access Is Off** on macOS when camera access is denied) and rescans every second; on macOS, directions to **System Settings > Privacy & Security > Camera** are written to the log and covered in the [installation guide](installation.md#macos). Opening the header bar's **Source** menu or the immersive side panel also triggers a rescan.

Softsink lists discrete-resolution **MJPEG**, **YUYV**, and **NV12** modes (on macOS, AVFoundation delivers modes as **YUYV** or **NV12**). For stepwise frame intervals, it uses the shortest interval.

- **Automatic mode selection**: When no mode is saved for the device, Softsink first considers 16:9 modes of at least 1920x1080; if there are none, it considers 16:10 modes of at least 1920x1200; otherwise it considers all modes. Within the chosen group, it picks the highest frame rate, breaks ties by largest resolution area, and prefers uncompressed **YUYV** or **NV12** over **MJPEG**. That way, a card whose fastest modes are small (for example, 1024x768) or 4:3 still opens at a widescreen resolution when one is available. If the preferred mode cannot start, Softsink tries the remaining advertised modes in preference order before moving on to another device.
- **Manual mode selection**: Choosing a mode saves it per device and reuses it as long as the device still advertises it. If a saved mode fails to start while the device remains connected, Softsink drops the saved mode and falls back to automatic selection.
- **Stream recovery**: If the active source is unplugged or its stream fails, Softsink rescans capture devices. If that source is still listed and had delivered frames, Softsink retries it first; otherwise it switches to another capture device. A source switch proceeds if stopping the previous stream fails. If no source starts, Softsink clears the picture, shows **No Signal** (or **Camera Access Is Off** on macOS if camera access is denied), and rescans every second. A source that starts without sending frames stays selected with a black picture. If an MJPEG stream fails to decode continuously for about a second, the window shows **Cannot Decode Video** over the last good picture and clears the message once video recovers.

## Layouts and Window Controls

### Linux and Windows

Softsink draws a borderless window with a minimum size of 640x360 logical pixels. Drag any window edge or corner to resize while the window is neither maximized nor fullscreen. In the **Framed** layout, Softsink rounds the top two corners on Linux while the window is not maximized; Windows 11 applies its standard corner rounding while the window is neither maximized nor snapped; and Windows 10 keeps the corners square. In the **Immersive** layout, corners are square on both platforms.

Two layouts are available:

- **Framed** (default): Places a fixed header bar above the video. The left side holds icon buttons for five menus: **Source**, an arrow entering a square; **Mode**, a square wave; **Scale**, a square inside a dashed outline; **Orientation**, a rectangle with rotation arrows; and **Options**, a gear. **Options** stays open while you click its toggles. The mute button and volume slider follow when the source has audio. **Mode** and **Orientation** are unavailable while no source is open. The right side holds the copy button, toggles for the **Immersive** layout and fullscreen, and minimize, maximize, and close buttons. Drag the header bar to move the window, or double-click it to maximize or restore the window.
- **Immersive**: Fills the entire window with video. Fullscreen always uses this layout. Moving the pointer or pressing `Tab` reveals a bottom bar with buttons for the side panel, copy, **Framed** layout, fullscreen, and close. The side panel holds **Source**, **Mode**, **Scale**, **Orientation**, and **Options**, with an **Audio** section above **Options** when the source has audio. The side panel stays open until you close it with its bar button, `Esc`, or a click outside the panel and bar. The bar slides away and the cursor hides 2 seconds after the last input unless the pointer rests over the bar, a control has keyboard focus, or the side panel is open. Drag the video to pan when the scaling mode allows it. To move the window on Linux, use your compositor's modifier+drag shortcut (such as `Super+drag` on GNOME); on Windows, switch to the **Framed** layout and drag the header bar.

### macOS

Softsink uses the system window borders with no separate system title bar and a minimum content size of 640x360 logical pixels, including the header bar. Outside fullscreen, Softsink's header bar sits at the top of the window: the standard macOS close, minimize, and zoom buttons are at its left end, followed by the five menus and the volume controls, and the copy and fullscreen buttons are on the right. There is no **Immersive** layout button and no Softsink minimize, maximize, or close button. Drag empty space in the header bar to move the window. Double-clicking it follows **Double-click a window's title bar to** in System Settings: **Fill** fills the screen, **Zoom** zooms the window, **Minimize** minimizes it, and **Do Nothing** does nothing.

The floating immersive controls appear only in fullscreen (`F11` or the fullscreen button), where the bottom bar has buttons for the side panel, copy, exit fullscreen, and close; revealing, auto-hiding, and side-panel behavior match the **Immersive** layout on Linux and Windows. In fullscreen, macOS shows its own title bar when the pointer reaches the top edge.

### Android

Softsink always runs full screen with the system bars hidden. Tap the video to show the bottom bar, which has only the side panel and copy buttons; every setting is in the side panel. The side panel stays open until you close it with its bar button, **Back**, or a tap outside the panel and bar. While the side panel is closed, the bar hides 2 seconds after the last input and **Back** exits the app. Video capture and audio stop while the app is in the background and resume when you return to it.

### Copying Frames

The copy button puts the current video frame on the clipboard with its rotation and flips applied. The image keeps the capture resolution, with width and height swapped at 90 and 270 degrees. It excludes the interface, scaling, zoom, pan, and black bars. The button is disabled while there is no video. After the frame is encoded, it shows a check for a second once the clipboard write succeeds on Windows, macOS, and Android, or once the compositor has processed the clipboard request on Linux (actual ownership is not guaranteed). When the floating bottom bar is used, the check also brings the bar back. On Linux, Softsink requests the clipboard while it still has focus and serves the PNG once ready, so you can switch windows and paste even before encoding finishes, as long as Softsink stays running.

### Keyboard Shortcuts

| Linux and Windows | macOS | Action |
| --- | --- | --- |
| `F11` | `F11` | Toggle fullscreen (desktop only) |
| `Esc` | `Esc` | Close an open menu, then the immersive side panel, then exit fullscreen (even while a control is focused) or clear keyboard focus outside fullscreen (desktop) |
| `Tab` / `Shift+Tab` | `Tab` / `Shift+Tab` | Reveal and focus the floating bottom bar in immersive layouts, or move focus across controls in the header bar, bottom bar, or side panel (desktop only) |
| Arrow keys | Arrow keys | Navigate open menus and submenus, or change the volume slider when focused (desktop only) |
| `Enter` or `Space` | `Enter` or `Space` | Activate the focused control (desktop only) |
| `Ctrl+C` | `Cmd+C` | Copy the current frame to the clipboard |
| `Ctrl+=` or `Ctrl++` | `Cmd+=` or `Cmd++` | Zoom in around the center of the video area |
| `Ctrl+-` | `Cmd+-` | Zoom out around the center of the video area |
| `Ctrl+0` | `Cmd+0` | Reset zoom and pan |

On desktop, global shortcuts continue to work while a control has keyboard focus. Android supports the `Ctrl` shortcuts (`Ctrl+C`, `Ctrl+=` or `Ctrl++`, `Ctrl+-`, and `Ctrl+0`) with a hardware keyboard.

## Scaling

Select a scaling mode from the header bar's **Scale** menu or the side panel's **Scale** section:

| Mode | Behavior | Zoom | Pan |
| --- | --- | --- | --- |
| **Fit** (default) | Fits the video inside the area and adds black bars when aspect ratios differ | Smooth, from 100% to 800% of the Fit size | Along any overflowing axis |
| **Fill** | Scales the video to cover the area and crops the overflow | Smooth, from 100% to 800% of the Fill size | Along any overflowing axis |
| **Stretch** | Scales width and height independently to fill the area | No | No |
| **Integer** | Uses the largest whole-number multiple that fits, or shows 1x cropped when the video is larger than the area | Whole-number steps, capped at eight times the normal Integer size when zooming in | Along any overflowing axis |
| **1:1** | Maps each video pixel to one physical screen pixel | No | Along any overflowing axis |

- **Controls**: On desktop, scroll over uncovered video with the mouse wheel or touchpad to zoom around the pointer, use the zoom keyboard shortcuts to zoom around the center of the video area, and drag uncovered video with the primary mouse button to pan. On Android, pinch with two fingers to zoom and drag with one finger to pan when the video overflows the screen. Panning stops at the edges of the video.
- **Resetting the view**: While zoomed, **Scale** shows the zoom level next to the selected mode, such as **Fill 250%** or **Integer 3x**, and offers **Reset Zoom**. **Reset Zoom** and `Ctrl+0` (`Cmd+0` on macOS) restore the default zoom and centered view. Changing the scaling mode, capture source, capture mode, or orientation also resets the view, while stream recovery on the same source and mode preserves it. Softsink does not save zoom or pan when you quit.
- **Window resizing**: Zoom stays relative to the size of the video area in **Fit** and **Fill**. **Integer** keeps the chosen multiple when you resize the window, even if shrinking the window puts that multiple above the zoom-in limit. If the window grows enough for a higher multiple to fit, **Integer** uses the normal size.

## Orientation

Use the header bar's **Orientation** menu or the side panel's **Orientation** section to rotate the video 0, 90, 180, or 270 degrees clockwise. **Flip Horizontal** swaps the displayed left and right, and **Flip Vertical** swaps the displayed top and bottom. The flips are independent and apply after rotation. Softsink scales the resulting image and remembers the orientation for each capture device.

## Audio Passthrough

Audio passthrough is enabled by default. Softsink plays audio from the same capture card as the active video source to the default system output (PipeWire on Linux, WASAPI on Windows, Core Audio on macOS, and AAudio on Android, requesting its low-latency playback mode). On Linux, Windows, and macOS, it captures through the card's system audio input. On Android, it reads PCM audio directly from the card's USB audio interfaces (UAC1 and UAC2) over the same USB access used for video, without requesting microphone access. While Softsink holds a card's audio function on Android, other apps cannot use that function, and Softsink releases it for Android when stopping or going to the background. When the kernel groups multiple audio functions on one USB card under a shared driver, Softsink leaves that driver attached if taking it would interrupt another bound audio or MIDI function; video continues, and Softsink audio may be unavailable. Audio starts and stops with the video stream.

- **Adaptive sync**: Keeps roughly 10 ms of audio buffered and subtly adjusts the resampling rate to absorb clock drift between the capture card and the output.
- **Mute Playback on Connect**: By default, audio pairs automatically and starts muted in Softsink when you open or switch sources. Click the speaker mute button to unmute at the displayed level, or move the volume slider to unmute at the new level. Connecting does not change the input's recording level or mute. An audio retry keeps your choice while the source stays selected. The option applies again when Softsink reopens a source after **No Signal** or returns from the background on Android. While muted on connect, if the input fails to apply a volume change, Softsink stays muted and you can try again. Turn off **Mute Playback on Connect** under **Options** in the header bar or side panel to use the usual source or software mute settings on future connections.
- **Controls**: Mute and volume changes take effect immediately, and moving the volume slider unmutes. By default, the volume slider and mute button each use the capture card's own input control when available: the system input control on Windows (always), on Linux when the card's active audio profile has an input route Softsink can control (for example, not under a pro-audio profile), and on macOS when the card exposes that control; and the card's own hardware volume or mute on the selected audio route over USB on Android when it is unambiguous. With a system control, Softsink shows and sets the same recording level or mute as system sound settings, follows changes made there, and shares that level and mute with other programs recording from the card. While muted on connect, the mute button shows Softsink's muted playback until you unmute. With either a system or hardware control, Softsink reads the input's current state without writing a default to it, keeps the balance between the card's channels when changing the level, silences its own playback at zero (even if the minimum system or hardware level is audible), and does not save or restore those values. When a control is unavailable on the system or card (or ambiguous on Android), it adjusts Softsink's own playback instead, saved in the `audio_software_volume` and `audio_software_muted` settings. Turn on **Force Software Volume** under **Options** in the header bar or side panel (off by default, selectable at any time) to make both the mute button and volume slider control only Softsink's own playback using those saved settings, leaving the system or hardware level wherever it is.
- **Missing or unavailable audio**: If a source has no paired audio input, Softsink hides the audio controls. If the source has an audio input that cannot start (including a 5-second startup timeout) or stops (including when a Windows stream failure halts audio), the mute button shows a dimmed speaker with an X and the volume slider is disabled while Softsink retries about once per second. On Android:
  - While the card sends successful but empty packets (for example, with no HDMI signal), Softsink keeps playback open and plays silence until samples arrive.
  - Softsink restarts the card's audio (keeping its hold on that audio function while retrying it, so Android's driver is not reattached) when about one second of USB packets in a row fail, when the incoming sample rate on a UAC2 card with a read-only clock drifts more than about 2% from the configured rate over a few seconds (for example, when the source switches between 48 kHz and 44.1 kHz), and on other temporary failures such as a clock reporting 0 Hz or a rate the interface cannot carry; these retry about once per second.
  - Unsupported formats or rates, a setup request the card rejects, or an audio function that cannot be isolated from another bound function mark audio unavailable without retrying until the source is selected again.

## Stats Readout

Turn on **Show Stats** under **Options** in the header bar or side panel to display an overlay in the top-left corner of the video area while video streams:

- **Stream header**: Active pixel format, resolution, configured frame rate, and measured presentation rate in FPS.
- **Timing table**: Average (`avg`), 99th percentile (`99%`), and maximum (`max`) times in milliseconds over the last 5 seconds, refreshed once per second:
  - **Latency**: From the capture timestamp to the present call. Click **Latency** or its arrow to expand or collapse its three stages: **Transfer** (capture to buffer dequeue), **Decode** (buffer copy and MJPEG decode), and **Render** (decode ready to present). On Android, **Transfer** starts when the capture thread reaps the first USB request containing a UVC packet for a frame, even if that packet has only a header. Both **Transfer** and total **Latency** exclude time before the thread reaps that request.
  - **Frame Time**: Gap between consecutive present calls.
- **Audio row**: Shown only when the source has a paired audio input. Reports current buffer depth in milliseconds and buffer underruns for the active stream, refreshed with the table; shows `-` while audio starts and `unavailable` when audio cannot start or has stopped. Click **Audio** or its arrow to expand or collapse indented **Volume** and **Mute** rows (collapsed by default), each reporting which control your edits change: `system` (the operating system's control on Linux, Windows, and macOS), `hardware` (the card's own control, set directly by Softsink on Android), `software` (Softsink's own playback), or `software (forced)` when **Force Software Volume** is on. Each shows `-` until audio has started and `unavailable` while audio is unavailable. Starting muted on connect does not change what the **Mute** row reports.
- **Graphs**: Per-frame plots covering the last 5 seconds. The latency graph scales to twice the median latency (rounded up to a multiple of 5 ms). The frame-time graph scales to twice the configured frame interval, so a steady stream sits at mid-height and a dropped frame reaches the top.

Before initial figures arrive, or whenever no frame has been presented for more than a second, measured values display `-` and the graphs stay empty.

## Screen Blanking

While **Keep Screen Awake** is on (the default), Softsink inhibits screen blanking for as long as it runs, even when no capture device is connected or no video is streaming. It uses `org.freedesktop.ScreenSaver` on the session D-Bus on Linux, `SetThreadExecutionState` on Windows, an IOKit display sleep assertion on macOS, and `KEEP_SCREEN_ON` on Android. Softsink releases the hold when you turn the option off or when it exits. On Android, `KEEP_SCREEN_ON` applies to Softsink's window, so it takes effect only while the app is in the foreground.

Turn off **Keep Screen Awake** under **Options** in the header bar or side panel to let the screen blank. The toggle and saved setting always reflect your choice, even when the platform's sleep-inhibition service is unavailable.

## Settings

Settings are stored by platform:

- **Linux**: `$XDG_CONFIG_HOME/softsink/config.toml` when `XDG_CONFIG_HOME` is an absolute path, or `~/.config/softsink/config.toml` otherwise.
- **Windows**: `%APPDATA%\Softsink\config.toml`.
- **macOS**: `~/Library/Application Support/dev.petris.softsink/config.toml`.
- **Android**: Inside the app's private storage (no user-visible file).

| Key | Description |
| --- | --- |
| `preferred_capture_source` | Name of the last manually selected capture source (string), omitted by default |
| `capture_mode_by_source` | Per-device saved capture modes (table keyed by device name), empty by default. Each entry holds `pixel` (`mjpeg`, `yuyv`, or `nv12`), positive integer `width` and `height`, and `interval` with positive integer `numerator` and `denominator` |
| `video_orientation_by_source` | Per-device rotation and flips (table keyed by device name), omitted when empty and for devices at the default orientation. Each entry accepts `rotation` (`"0"`, `"90"`, `"180"`, or `"270"`, `"0"` by default), `flip_horizontal` (`false` by default), and `flip_vertical` (`false` by default) |
| `video_scale_mode` | Scaling mode (`fit`, `fill`, `stretch`, `integer`, or `native`), `fit` by default |
| `window_layout` | Window layout on Linux and Windows (`framed` or `immersive`), `framed` by default |
| `window_size` | Logical `[width, height]` of two positive integers, omitted by default. Softsink tracks sizes reported on desktop or Android while unmaximized and non-fullscreen and saves the size on exit |
| `keep_screen_awake` | Whether Softsink inhibits screen blanking while running, `true` by default |
| `stats_visible` | Whether the stats readout is enabled, `false` by default |
| `stats_latency_expanded` | Whether the latency breakdown is expanded in the stats readout, `false` by default |
| `stats_audio_expanded` | Whether the audio control breakdown is expanded in the stats readout, `false` by default |
| `audio_software_controls_only` | Whether the mute button and volume slider always control only Softsink's own playback, `false` by default |
| `audio_mute_playback_on_connect` | Whether Softsink starts playback muted when you open or switch sources, `true` by default |
| `audio_software_muted` | Whether Softsink's own playback is muted, `false` by default. Used when `audio_software_controls_only` is enabled or no system or hardware mute control is available, except on connect while `audio_mute_playback_on_connect` is enabled |
| `audio_software_volume` | Softsink's own playback volume (`0.0` to `1.0`), `1.0` by default, saved when a slider drag ends. Used when `audio_software_controls_only` is enabled or no system or hardware volume control is available |

If the file is missing, Softsink starts with default settings. Unknown or retired keys and invalid values are treated as missing and fall back to their defaults. Valid sibling entries in `capture_mode_by_source` and `video_orientation_by_source` are kept when another device entry is invalid. Startup makes no changes on disk, and a later ordinary save writes a clean file with only the current recognized settings.

If the file has malformed TOML syntax, Softsink prompts before connecting to any capture or audio device. Choosing **Quit** or dismissing the prompt (including closing the window on desktop or pressing **Back** on Android) exits and preserves the exact file on disk. Choosing **Continue with Defaults** starts capture with default settings and permits a later ordinary save, including saving the window size on exit when reported on desktop or Android, to replace the file.

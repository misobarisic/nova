# Nova's Slint Android lifecycle patch

Vendored from the crates.io `i-slint-backend-android-activity` **1.19.1**
package, upstream Slint commit `5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`,
directory `internal/backends/android-activity`. Upstream source and licensing
notices are retained; the normalized registry manifest is used unchanged.

`androidwindowadapter.rs` is patched, plus one public function in `lib.rs`:

- Handle `TerminateWindow` by disabling drawing before the event returns. Upstream
  1.19 itself calls `SkiaRenderer::suspend()` there, while android-activity still
  owns the valid old native window, so Skia invokes `RenderingTeardown` with the
  original GL surface current.
- Enable drawing and request a fresh frame after `InitWindow` successfully
  associates the renderer with the new window.
- Suppress `do_render()` between window termination and successful initialization,
  including queued redraws and animation wakes.

- `set_logical_long_side()` fixes the logical length of the window's longer side
  instead of using the display density. Nova's TV layouts are drawn for a
  1920 x 1080 canvas, but Android TV reports a density that leaves 960 x 540.
  The scale is recomputed on `InitWindow`, resizes and configuration changes;
  without a fixed length the upstream density behaviour is unchanged.

The root `[patch.crates-io]` selects this backend; Slint's core (apart from the Flickable patch in
`vendor/i-slint-core`), API, and renderer
remain pinned upstream at 1.19.1. On a Slint upgrade, compare the upstream window
lifecycle handling and remove this patch once equivalent teardown is provided.

Nova's mpv notifier and recovery policy live in `crates/player/src/lib.rs` and
`crates/player/src/android_recovery.rs`. The policy tests run on desktop, but
native surface/context lifetime and decoder recovery need device validation:
repeat switching apps, lock/unlock, rotation, paused playback and initial loading
with HW+, HW and SW. Capture `adb logcat -s nova-player` and confirm teardown
release/completion precede setup on a different EGL context, with one recovery
submission per interrupted session/window cycle.

The ordering is required by [mpv's render API](https://github.com/mpv-player/mpv/blob/master/include/mpv/render.h):
all OpenGL render API calls, including freeing a context, require the same GL
context used at creation to be current.

Android remote transport keys map to private-use strings because Slint 1.19
has no media Key variants: U+E100 play/pause, E101 play, E102 pause, E103 stop,
E104 next, E105 previous, E106 rewind, E107 fast-forward. AppWindow consumes
these before text inputs; the player handles them while mounted. Volume keys
retain system handling. Gamepad A/B map to Select/Back; other gamepad keys keep
upstream handling.

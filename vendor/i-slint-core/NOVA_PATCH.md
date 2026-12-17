# Nova's Slint core Flickable patch

Vendored from the crates.io `i-slint-core` **1.18.0** package, upstream Slint
commit `bd20dab8529add087b5cbc81aec70bf30861ae4c`, directory `internal/core`.
Upstream source and licensing notices are retained; the normalized registry
manifest is used unchanged.

`items/flickable.rs` is patched in one place, `should_capture_mouse_direction`:

- Upstream, a Flickable takes over a touch drag as soon as it has moved more
  than 8 logical px on an axis the Flickable can pan, within 500 ms of the
  press, whatever the drag's direction. A quick sideways flick over a vertical
  list often arrives as one large move (say 30 px across and 10 px down), so the
  list scrolled and a `SwipeGestureHandler` inside it (Library categories,
  Detail seasons) never saw the swipe.
- Patched, a Flickable that can pan along one axis only also needs the drag to
  move at least as far along that axis as across it. Flickables that pan both
  ways keep the upstream rule. Sideways rails inside vertical pages benefit the
  same way: the page no longer takes a mostly horizontal drag from the rail.

The root `[patch.crates-io]` selects this crate. On a Slint upgrade, re-apply the
change to `should_capture_mouse_direction` or drop it if upstream gains an
equivalent direction check.

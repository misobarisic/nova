# Nova's Slint core Flickable patch

Vendored from the crates.io `i-slint-core` **1.19.1** package, upstream Slint
commit `5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, directory `internal/core`.
Upstream source and licensing notices are retained; the normalized registry
manifest is used unchanged.

`items/flickable.rs`, `should_capture_mouse_direction`:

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

`input.rs` and `window.rs`, a held-back press that becomes a drag:

- Upstream, a Flickable or `SwipeGestureHandler` holds each press for 100 ms
  before the items inside see it. A sideways flick over a vertical list that
  ended sooner was lost, and the card under the finger could count it as a tap.
- Patched, once the pointer has moved more than 8 px and the item holding the
  press has not taken the drag, the press goes through at once, followed by the
  move. Drags the holding item takes, taps and holds are unchanged.
- A `SwipeGestureHandler` that held the press and found nothing inside to take
  it keeps the drag, as it already did when it was not the item holding it.
  Otherwise moves reached it only inside its own geometry, so Library's narrow
  edge strips rarely saw a swipe leave them. An item the pointer reaches outside
  the strip does not end the gesture either, and once the handler is swiping the
  release no longer replays the held press as a tap (1.19 replays it otherwise).
- `tests/library/category_swipe.rs` covers it. Nova Reader carries the same
  change, with `tests/nested_flick.rs`.

`input.rs`, a second finger during a held-back press:

- When a second finger lands, `TouchState` releases the first one under the
  second one's id. Upstream 1.19 resolves a held press only for a release with
  the same id, so the press arrived later without a release and could open a
  hold menu. Patched, any touch release resolves it, as in 1.18.

`input.rs`, the move after a release:

- Once the item holding the pointer gets the release, a move at the same place
  refreshes what is hovered. Upstream it carries the lifted finger's id, so a
  `TouchArea` that follows a finger before its held-back press (Home's banner
  and cards) took it for a new touch and measured the next one from there: the
  banner flashed its neighbour. Patched, that move has no finger (id 0).
- `tests/home_motion/showcase_swipe.rs` covers it.

`window.rs`, focus inside a Flickable:

- Upstream 1.19 glides to a control that gets focus out of view. Pages already
  scroll to the focused control themselves, and both together overshoot (TV
  stream offers ended up off screen). Patched, the reveal is immediate, as in
  1.18.

The root `[patch.crates-io]` selects this crate. On a Slint upgrade, re-apply
these changes or drop the ones upstream has gained an equivalent for.

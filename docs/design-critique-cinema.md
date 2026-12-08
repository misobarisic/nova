# Design critique: the Cinema redesign (impeccable method) and a motion plan

⚠️ DEGRADED: single-context (delegated read-only run; native platform, so no detector)

Date: 2026-12-08. Branches: `ui/redesign` (`nova-wt-design`, `45ec449..HEAD` plus uncommitted Settings/Advanced work) and
`ui/tv-redesign` (`nova-wt-tv`). Line numbers are from `nova-wt-design` unless marked **[tv]**.

**Method.** The impeccable plugin (v4.13.1) is installed under `~/.claude/plugins/cache/impeccable/` but is not exposed to
this agent as a callable skill. Its launcher did run: `impeccable context` found no PRODUCT.md/DESIGN.md, so this is a
scoped critique of existing code. Slint is a native UI, so the method is Assessment A only: the `critique`,
`critique-rubric`, `animate` and `mode-operate` references, applied by hand. The detector reads only web markup and does
not apply. Nothing was built or run. Evidence: the 18 real-app PNGs in `/tmp/claude-1000/nova-design/impl/` (phone
412x915, desktop 1440x900, **amber accent**, fixture data), the `.slint` sources and the approved `preview/index.html`
and `tv.html`. **No TV screenshots exist** (`tv-impl/` is empty), so every TV finding comes from the code and is marked
verify. User decisions (violet default, warm charcoal, poster cards, card and button presets, full-screen streams,
collapsed Advanced, TV 96x38) are taken as given.

**Mode: Operate** (browse, pick, play). The bar is a familiar media-app shell done precisely. The world's one signature
move is right: the warm theatre-dark chrome lets the artwork carry the colour.

## What the redesign got right (keep)

- The palette is now one warm neutral family (`cinema.rs:20-32`). The text ramp is computed at >=4.8:1 on every surface,
  `text_hint` was raised to `TEXT_3`, and glow and side-stripe selection are gone (`cinema.rs:127-128`). This closes the
  old critique's issues 2 and 3.
- Focus is a white double ring with a gap (`NvFocusRing`, `nv-controls.slint:13`, `focus_ring #fff`). It reads on
  artwork and on accent fills. This closes old issue 4, where it is actually used (see F2).
- Home has one primary action: the Resume hero with a solid fill and an outlined Details (`home.slint:1418-1500`).
  Detail likewise has one solid Resume. Hierarchy is much clearer than before (old issue 5).
- Streams lead with quality, one meta line and visible download (`streams-new-*.png`). This is a big readability gain
  over `streams-old-*`.
- Phone Settings is calm: grouped cards, icon + title + one line, search first.
- Motion policy is real. Nearly every `animate` reads an `Anim` token, and controls (`control_state`) are kept separate
  from hover and page transitions.

## Heuristic scores (Nielsen, 0-4)

| # | Heuristic | Score | Key issue (next point) |
|---|---|---|---|
| 1 | Visibility of status | 3 | Stream loading is just text, and placeholders are emoji (F9) |
| 2 | Match real world | 4 | Media-app conventions throughout |
| 3 | User control | 3 | Redundant Back on the More tab root; desktop Detail opens on a near-empty tab (F4) |
| 4 | Consistency | 2 | Shared controls barely adopted: 31 ad-hoc focus borders, two status-pill builds (F2, F7) |
| 5 | Error prevention | 3 | n/a-ish; no issues seen |
| 6 | Recognition | 3 | The Advanced row says the same thing on every page (F10) |
| 7 | Flexibility | 3 | Good keyboard model; See all and Advanced are not keyboard-reachable (F8) |
| 8 | Minimalist | 3 | Status pills on every Library poster (F6) |
| 9 | Error recovery | 3 | Not exercised in the shots |
| 10 | Help | 3 | Key hints on the stream page are good |
| | **Total** | **30/40** | Good; consistency is the weak point |

## Issues ranked by impact

### F1 (P1). TV row scrolling jumps instead of gliding [tv]
- Where: `home.slint:2323,2329` **[tv]** write `rail_*.content-x` directly; `kb_scroll_to` sets `land_scroll.content-y`
  directly (`home.slint:2377` **[tv]**). Library and Discover grids follow the same pattern.
- Wrong: with a D-pad, each press makes the row snap sideways by one card pitch and the focused card's 1.1 scale plays
  in place. The eye loses the focus. The approved `tv.html:111,117` animates the track and the vertical stack
  (300 ms ease-out). This is the single biggest gap between the preview and the build on TV. See motion item M1.

### F2 (P1). The new design language is barely adopted, so focus and state are inconsistent
- Where: the `Nv*` controls are used only in `home.slint` (4 sites) and `profiles.slint` (2) (**[tv]**: home 7, profiles
  1). There are still **31** ad-hoc `border-color: Theme.current.focus_ring` inline borders, e.g. the Library cards
  (`library.slint:758-759`, 2px inside the card, no gap), the stream rows (`stream-selector.slint:324-325`) and the
  Detail tabs (`detail.slint:156-157`). The Detail hero Resume is hand-built (`detail.slint:1273`). The stream filter
  chips are not `NvChip`.
- Wrong: keyboard and TV focus look different from page to page (outside double ring vs inside border). Hover and
  pressed states differ too: `NvIconButton` has no `animate background` and no own `FocusScope`
  (`nv-controls.slint:105-124`).
- Fix: move the remaining pages onto `NvButton`, `NvChip` and `NvFocusRing`, in order of traffic: Detail hero, stream
  chips and rows, Library cards, Detail tabs. Give `NvIconButton` `animate background { duration: Anim.hover_fast; }`.
  Effort: medium; visually low risk.

### F3 (P1). The 12px type floor in the tokens is not enforced on the main surfaces
- Where: `NovaTheme.fs-caption` is 12px (`globals.slint`). Yet `home.slint:107,359,389,534,538,657,663` still set
  `InterfaceStyle.tv ? 18px : 10px`, and there is 11px at `home.slint:45,66,87,2896,3177,3298`, `discover.slint:490,708`
  and `library.slint:884`. The "15%" under the Continue cards (phone shot) is 10px.
- On TV the same lines give 16-18px, under the 20px `fs-caption` TV floor.
- Fix: replace these literals with `NovaTheme.fs-caption` / `fs-meta` (about 17 lines). Effort: small.

### F4 (P1). Desktop Detail opens on an almost empty Overview, and tab order differs by width
- Where: `DetailTabOrder.tabs` (`detail.slint:107-113`) leads wide layouts with Episodes (`[3, 0, 5, 6, 4]`), but
  `detail_tab` defaults to 0, Overview (`detail.slint:254`). `impl-detail-desktop.png` shows Overview selected in
  slot 2, with only a "Keep offline" chip under it, because Cast and More like this moved to their own tabs.
- Fix: on open, select the first tab of the current order (Episodes for series, Overview for films). Alternatively,
  give the wide Overview the synopsis, facts and artwork, so it is not a dead tab. Verify what `src/app/detail.rs`
  sets on open (it sets 3 only on some paths, `:2882,3050`). Effort: small.

### F5 (P2). The desktop Home hero pushes the first row below the fold
- Where: `impl-home-desktop.png`. The hero fills about 62% of 900px. The Continue posters are cut at about 270px, with
  no titles visible, and the top 330px of the hero is empty, blurred artwork.
- Fix: cap the hero at about 52-55% of the height on wide windows, or use the landscape card shape for Continue on
  desktop by default, so one full row (art + title) is visible without scrolling. The Backdrop size setting already
  exists. Retune its Medium for 16:10. Verify at 1920x1080 too.

### F6 (P2). Status pills on every Library poster compete with the artwork
- Where: `library.slint:791-820` (a second pill build, not `NvStatusPill`, `nv-controls.slint:158`), and
  `impl-library-*.png`. There are 12 saturated pills in 5 hues on 12 posters. The On Hold yellow (`st-hold #d4a72c`)
  is near the amber accent.
- Wrong: on an Operate grid, colour should mark exceptions. Here every card is labelled, and "Watching" repeats what
  the progress bar already says.
- Fix: use `NvStatusPill` everywhere (TV sizes differ now: 18px here vs `fs-caption` 20px). Hide the pill when the
  grid is filtered or grouped by that status. Consider a quieter style (a dark translucent fill with a coloured 6px
  dot and the label) so the poster leads. Effort: small.

### F7 (P2). Two back buttons and a stray Back on a root tab
- Where: `impl-settings-desktop.png` shows a back chevron on the Settings index and another on the Display pane, in a
  two-pane layout where nothing is "behind" the pane. `more.slint:472` shows a Back on the More tab on phone
  (`show-back: root.narrow`), which is a bottom-bar root.
- Fix: hide the pane Back when `settings_two_pane`. Drop Back on bottom-bar roots (system Back still goes Home).
  Effort: small.

### F8 (P2). See all and Advanced are not real controls for keyboard, TV or screen readers
- Where: `NvSectionHeader`'s action (`nv-controls.slint:190-194`) is a bare `TouchArea`: no `accessible-role`, no
  focus, no hover. The Advanced disclosure (`settings.slint:2606-2632`) has a role but no `FocusScope` or ring, and no
  expanded state. Its chevron swaps between two icons instantly (`:2623-2624`).
- Fix: build See all as an `NvButton { kind: 2; dense: true; }` with the chevron as a child. Give Advanced the
  `NvFocusRing` and include it in the kb zones. Rotate a single chevron as `downloads-page.slint:41-42` already does
  (see M9). Effort: small.

### F9 (P2). Loading states: emoji placeholders and a text-only stream wait
- Where: `"🎬"` placeholders at `home.slint:295,515,602` and `library.slint:777`. The streams' empty state while
  loading is the text "Loading streams…" (`stream-selector.slint:1108`).
- Wrong: emoji placeholders are a known generated-UI tell. On the warm canvas the clapperboard is the most colourful
  thing on an unloaded row. The stream page, the moment between "I want to watch" and playback, shows a blank list.
- Fix: use a plain `home_artwork_placeholder` surface with a 1px `line` edge and no glyph. On the stream page, show 3
  skeleton rows (52x28 badge block plus two text bars) with a slow opacity pulse (see M8). Effort: small.

### F10 (P3). The Advanced row's subtitle is the same on every page
- `settings.slint:2619`: "Player internals, caches and fine tuning" appears on Display, Theme, Look and feel, Player and
  Home. Pass a per-page summary (e.g. Theme: "Grid spacing and fade strength"). Also, `SettingsBridge.advanced` is one
  global, so opening it on one page opens it on all of them. Fine if intended; verify it is.

### F11 (P3). The More profile card can render empty
- `impl-more-*.png` show a card with only "Switch": every child is `if profile.active` (`more.slint:480-497`). With no
  active profile (fixture, guest or first run) the card is blank. Show the default profile, or hide the card. Verify
  with real data.

### F12 (P3). Smaller polish
- Desktop Detail has a ~100px gap between the title and the year (`impl-detail-desktop.png`), probably a reserved
  logo slot. Collapse it when there is no logo (verify).
- The stream rows' "Direct · English" row has no quality badge, so its title sits in the badge column's gap. Reserve
  the column, or show a "Direct" badge.
- The 4K pill (`quality-4k`, near-white) is the brightest mark on the stream page. It outshouts Recommended and
  Play. Use the outlined style with bold text, or a warm off-white at lower contrast.
- The phone stream titles elide the informative tail (`Harbor.Lights.S01E03.216…`). Elide in the middle, or let the
  meta line carry it (it does). Low priority.
- On phone, the Home search button is a rounded square, while the Detail icon buttons are circles. Use `NvIconButton
  { glass: true; }` for both.
- The Library grid/list toggle's selected wash looks clipped on its left half (`impl-library-*.png`, verify).
- The Settings group headings ("Language", "Artwork and metadata") are indented 20px past the card edge
  (`impl-settings-desktop.png`). Align them to the card's x.

## Phone / Desktop / TV notes

- **Phone**: solid. The five-tab bar is labelled and the Resume hero is well judged. Fix F3 (10px), F7 (Back on More)
  and F9. The Detail title is centred while everything below it is left-aligned (`impl-detail-phone.png`). That is
  the Title alignment setting; check its default reads well.
- **Desktop**: F4 and F5 are the visible problems. The More right pane is still blank when nothing is selected
  (`impl-more-desktop.png`, old critique "missed moment"): select Calendar/first, or show a quiet summary.
- **TV** (verify everything; no shots): the 96x38 margins exist (`globals.slint:8-11` **[tv]**). Card focus scale is
  1.1 (`tv-focus.slint:35` **[tv]**, as in the approved `tv.html:121`). With the 24px minimum gap, a scaled poster
  plus its 7px ring reaches about 19-20px into the gap. Check that the right neighbour does not paint over the ring
  (Slint draws later siblings on top), and that the top ring is not clipped by `content_host`'s `clip: true`
  (`home.slint:2582` **[tv]**). Library on TV gives posters card chrome (`library.slint:771` **[tv]**), unlike the
  chromeless posters elsewhere.

## Part 2: motion

**Thesis.** *Focal moment*: on TV, the hero artwork crossfading to whatever the D-pad rests on. That is the one
"cinema" moment, and it is already in the approved preview. *Continuity*: rows glide to keep focus in view, and the
TV rail opens over a dimmed page. *Feedback*: focus scale, button fills, toggles. *Budget*: everything at 100-300 ms.
Nothing loops except loading indicators. Spatial moves drop out when motion is off, while fades and colour changes
stay.

**Tokens.** `Anim` (`nova-kit/.../anim.slint`) has hover_fast 120, hover_lift 150, control_state 140,
transition_fade 220, transition_slide 260 and nav_feedback 220. The preview's easing is `cubic-bezier(0.2, 0.7, 0.2, 1)`
for arrivals. Slint needs easing as a literal, so use that literal wherever this plan says "decel", instead of the
weaker `ease-out` keyword used today. Add two durations to `Anim`: `focus: (enabled && hover) ? 120ms : 0ms` (TV
focus, see M2) and `scroll: (enabled && transitions) ? 240ms : 0ms` (M1).

### Missing or wrong, ranked

| # | Where | What | Why |
|---|---|---|---|
| M1 | **[tv]** `home.slint:2313-2386` `kb_follow_landing`/`kb_scroll_to`; same in Library/Discover grids | Animate the scroll offset: put each rail's row in an inner `Rectangle` and animate its `x` (and the rows stack's `y`) to the target, `Anim.scroll` (240 ms), decel. TV rails are D-pad-only, so no flick conflict. On phone/desktop keep the Flickable. A retargeted `animate` continues from its current value, so a held D-pad stays smooth. | F1: focus continuity is the TV's whole navigation model; the approved preview does it in 300 ms |
| M2 | **[tv]** `tv-focus.slint:37` (`duration: 120ms`), `nv-controls.slint:73` (`120ms` literal), `home.slint:42` (120ms), `sidenav.slint:99` (100ms) | Replace the literals with `Anim.focus` / `Anim.hover_fast` | **No reduced-motion path**: these run with motion switched off. With motion off the scale should still apply, but instantly |
| M3 | **[tv]** `home.slint:2617-2623` hero `Image`, text at `:2645-2646` (180/160ms literals) | A real crossfade: two `Image` layers (front/back), with the incoming opacity going 0→1 over `transition_slide` (~260-300 ms) and the outgoing staying until the fade ends. Swap the source only after focus has rested about 250 ms (the preview waits 280 ms, `tv.html:808`). Text fades out 120 / in 160 on `Anim.transition_fade`. | Today the source swaps instantly while the old art sits dimmed at 0.55, so the art pops. The literals also ignore the motion switch |
| M4 | **[tv]** `sidenav.slint:223-256` rail expand | Panel `width` 96→320 animated `transition_slide`, decel (the page keeps its collapsed inset, so this is not a layout animation). Make the dim layer always present with `opacity` 0↔0.6 on `transition_fade`; labels `opacity` 0→1 delayed 60 ms. Exit at ~70% of the duration. | It snaps today; `tv.html:134-146` animates it. Opening the rail is a spatial change worth explaining |
| M5 | `home.slint:3077,3126,3160,3193` (`reveal-delay: i * 30ms`) | Cap the stagger like the others: `Math.min(i, 8) * 30ms` | Uncapped: card 20 waits 600 ms. Off-screen cards show up late when scrolled to |
| M6 | `detail.slint:955-958` (fade-in only, after a 40 ms timer) | Add `y` 16px→0 on `transition_slide` decel next to the fade. Close with a 150 ms fade, or keep the instant cut, but entering and leaving should differ. | Entering Detail is the app's main transition; fade alone reads as a flash on bright backdrops |
| M7 | `home.slint:312,352` progress fills | `animate width { duration: Anim.transition_slide; easing: decel; }`, enabled only after the first paint (the same deferred-flip trick as `detail.slint:950`) | After playback the bar should *grow* to the new spot: it acknowledges that the watch was saved |
| M8 | `stream-selector.slint:1108` (loading) | 3 skeleton rows; opacity 0.5↔0.8 on a 1.2 s `animation-tick()` loop, gated by `Anim.enabled && Anim.transitions` (static at 0.6 otherwise). The existing row stagger (`:306`, capped at 192 ms) then brings in the real rows. | F9: shows the system working at the moment of highest intent |
| M9 | `settings.slint:2623-2624` Advanced chevron; the expanded rows | One chevron, `transform-rotation` 0↔180° on `Anim.control_state` (as `downloads-page.slint:41-42`). The revealed rows fade in (`opacity` on `transition_fade`), with no height animation. | The disclosure state change is legible; animating the height of a long settings list would be janky |
| M10 | `stream-selector.slint:43` refresh spin (450 ms) | Shorten to 360 ms, and gate it on `Anim.enabled && Anim.transitions` only (today it also needs `Anim.hover`, so turning off "hover effects" stops refresh feedback) | It is feedback, not hover |
| M11 | `stream-selector.slint:318-320` row background; `nv-controls.slint:105` NvIconButton | `animate background { duration: Anim.hover_fast; }` | Hover snaps here while every other control fades |
| M12 | kit `menusheet.slint:75` (`transition_slide` both ways) | Exit at about 70%: `duration: root.open ? Anim.transition_slide : Anim.hover_lift` (150 ms) | Exits should be faster than entrances; a closing menu is not something to wait for |
| M13 | Easing across `home/detail/library/discover/settings` (`ease-out` keyword) | Switch arrivals (page push, reveal, sheet) to `cubic-bezier(0.2, 0.7, 0.2, 1)`. Keep `ease-in-out` for hover lift and crossfades. | It matches the approved preview; the stronger deceleration makes 260 ms feel quicker |

### Existing motion checked (keep as is)

- Page push (28% slide + fade, `home.slint:2590-2593`, `settings.slint:2328`, `appwindow.slint:1432-1440`) at 260/220 ms
  is within the routine-transition band and gated. Keep it.
- Detail tab underline glide (`detail.slint:146-147,182`) at 220 ms has a proper motion-off path (it snaps to
  `selected-slot`). 160-180 ms would feel crisper; optional.
- Phone/desktop showcase crossfade (`home.slint:1162`, `mix`) is gated and skipped when motion is off. Good.
- Toggles and segments (kit `settings-controls.slint:121,136,498,512`) use `control_state` 140 ms and keep working with
  hover off. Correct.
- Nav: the rail and bottom-bar highlight snaps, and the icon grows 2px (`sidenav.slint:27-60`). The no-glide choice is
  documented in `anim.slint`. Keep it; don't add a marker glide. One caveat: the pop animates the icon `width`
  (`sidenav.slint:101-142`), a layout property. If the bar ever stutters, use `transform-scale` (1.0→1.08).
- Card hover lift moves a child while the TouchArea stays put (`home.slint:296`, `library.slint:762`), which is the
  right pattern (no edge flicker).
- The stream row stagger is capped (`stream-selector.slint:306`), and so are Discover (`discover.slint:646`) and
  detail-extras (`detail-extras.slint:247`).

### Reduced motion: what "off" should still show

The focus ring and scale (instant), button and toggle colour changes (`control_state` already stays on unless the
master switch is off), the progress fill (instant), and the skeleton (static). Everything spatial (slides, rises, rail
width, scroll glide) goes to 0 ms. The audit found four literal-duration sites that skip this (M2, M3). Slint 1.18 does
not read the OS setting, so the Look and feel switch stays the only control. Wire it to Android's "Remove animations"
at startup if the backend can read it (verify).

## Quick wins (under an hour each)

1. F3: put the 17 sub-12px literals on `NovaTheme.fs-caption`/`fs-meta`.
2. M2: replace the 4 literal TV/hover durations with `Anim` tokens.
3. M5: cap the Home stagger at 8.
4. F4: open Detail on the first tab of the current order.
5. F8: build See all as an `NvButton`; give Advanced a focus ring and a rotating chevron.
6. F9: drop the emoji placeholders.
7. F7: hide the redundant Back buttons (the two-pane Settings pane, the More root).
8. M11/M12: animate the stream row and icon button backgrounds; speed up the menu-sheet exit.
9. F6: render Library pills with `NvStatusPill`; hide them when filtered by status.
10. F10: give each page its own Advanced subtitle.

## Verify with a running app (when memory allows)

TV at 1920x1080 with margins Normal: focus scale overlap and ring clipping at row edges (F12, TV notes); D-pad held
for 2 s along a row (M1 and M2 must not queue); hero crossfade after M3. Desktop: F4 default tab, F5 fold, the Detail
title gap. Violet accent shots: every shot here is amber, so check the violet `primary_button #7c4df0` + white
(~5.4:1) and `text_selected #b9a3ff` on the Detail tabs.

Questions skipped: delegated run.

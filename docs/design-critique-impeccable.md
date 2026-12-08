# Design critique (impeccable method, applied to the Slint UI)

Date: 2026-12-07. Method: the impeccable skill (v4.13.1) is written for web frontends and its launcher/skill was not
invocable here, so its principles (typography, colour/contrast, spacing, hierarchy, states, accessibility, motion,
"AI slop" tells, Operate-mode restraint) were applied by hand. Nova is an Operate/media-browsing surface: the right
ambition is precision and restraint, not decoration.

**Evidence limits.** Nothing was built or run (coordinator memory rule: no cargo on this 14 GB machine), so there are no
fresh screenshots. Findings come from `crates/ui/*.slint`, the shared palette in
`../nova-kit/crates/ui-base/slint/theme.slint` and the repo's onboarding PNGs (`assets/onboarding/0*.png`, viewed:
03-playback-preferences). Contrast ratios are computed from the palette hex values (WCAG), not measured on screen.
Items marked "verify" need a real look. No code was changed.

What is already good (keep): a real token system (`ThemePalette`, roles not hex), true-black mode, 8 accent choices,
a bundled single typeface (Roboto) with emoji fallback, a dedicated TV mode with `InterfaceStyle.tv` size branches in
~15 files, a 224px labelled TV rail, 105 `accessible-role` annotations, motion that respects a disable switch, and
headless layout tests. The onboarding card is clean and quiet.

## Top issues, ranked by impact

### 1. Tiny text on the main browsing surfaces (all form factors; worst on desktop/phone cards)
- Where: `home.slint:106, 326, 343, 486, 490, 609` (`font-size: InterfaceStyle.tv ? 18px : 10px`, 7 occurrences); 11px at
  `calendar.slint:56,61`; 12px in all four `bottomnav.slint` labels (:91,131,171,211) and 43 other 12px uses. Size census
  across `crates/ui`: 47x14px, 43x12px, 24x13px, 4x11px, plus the 10px set.
- Wrong: 10px bold badge text and 10px date/metadata on Home cards is below any readable floor on a desktop monitor
  and is the app's primary surface. Combined with low-contrast tone (issue 2) it is the biggest legibility problem.
- Fix: set a floor of 12px (badges, uppercase/bold allowed) and 13px for metadata; 11px only for non-essential
  captions. Introduce `Type.caption/body/label/title` globals in the kit theme and replace literals; at the same time
  collapse the 19 distinct sizes (11-13, 15, 17, 19, 21, 23, 26...) onto a ~1.2 modular scale
  (12/14/17/20/24/29/35). The TV branches already look like a 1.25 scale (18/22/29): make that the model.
- Effort: small for the floor (10 lines), medium for the scale refactor.

### 2. Muted/hint text fails contrast on the canvas
- Where: `theme.slint` dark palette: `text_hint #6c6c7d` on `canvas #0f0f12` is ~3.6:1, `text_disabled #5c5c6e` ~2.9:1
  (disabled is exempt, hint is not). Used for real content in `library.slint:930,940`, `discover.slint:448,464,495,692`
  and 16 sites total (search placeholders, empty states, counters). `text_muted #8a8a9a` is ~5.5:1 (fine).
- Also: white `on_accent` on `accent #8b5cf6` is ~4.2:1, under 4.5:1 for the 13-14px labels on primary buttons
  (visible in the onboarding "Start using Nova" / "Dark" segment screenshots).
- Fix: raise `text_hint` to about `#8a8a9a`-ish minimum (target >=4.5:1; ~`#80808f`) and keep a separate lower token only
  for disabled. For primary buttons darken the accent fill to `#7c4df0` (existing `accent_pressed`, 5.4:1 with white) or use
  semibold 15px+ labels. Re-check the 7 non-purple accent choices and the true-black palette the same way.
- Effort: small (token values) plus a verification pass over accents.

### 3. Default "AI slop" look: violet accent + dark navy glass + glow/scrim decoration
- Where: `accent #8b5cf6`, `focus_ring #8b5cf6`, `accent_soft #a89af5` (theme.slint); navy-slate surfaces (`#111827`,
  `#1b2538`, `#0b1221`) alongside neutral-violet greys (`#0f0f12`, `#232330`) - two competing neutral families; a
  `nav_selected_glow` token; 8 tinted-scrim SVG families x 4 scrims; gradient bottom bar
  (`bottomnav.slint:~48`, `#00000000 -> #000000ed`); 3px accent edge on selected index rows (`more-index.slint`,
  `sidenav.slint:92`).
- Wrong: indigo/violet-on-near-black is the single most common generated-UI palette; the side-stripe selection edge and
  glow are listed as tells. It makes Nova look like every other media dashboard, and the surface palette mixes cool slate
  and violet-grey greys, so cards (`#111827`) sit on a canvas (`#0f0f12`) of a different hue.
- Fix: pick one neutral family (tint all greys toward the accent hue by the same small chroma); choose an accent with a
  point of view tied to the product (warm amber/vermilion "projector" tone is the opposite of the dark-violet default) and
  keep violet as one of the 8 user choices; drop the glow token and replace side-stripe selection with a full-row
  wash + bold label (the wash already exists in `selection_wash`). Do not just recolour: decide the brand first.
- Effort: medium (palette), small (remove stripe/glow).

### 4. Focus indicator is the accent colour itself (invisible on accent fills; weak on cards)
- Where: `focus_ring: #8b5cf6` equals `accent`; rings at `home.slint:271,453,537,890`, `sidenav.slint:92` (2px). On
  `accent` buttons/segments (onboarding primary, selected chips, selected calendar day) the ring has 1:1 contrast with
  its own fill. On `#111827` cards it is ~3.3:1, borderline for the 3:1 non-text minimum, and 2px at 1080p TV distance is
  thin. Home card focus is a 2px border only (`root.focused ? 2px : 0px`), with no scale/lift, so on a poster grid at 3 m
  the focused item is hard to find.
- Fix: dedicated `focus_ring` token that is high-contrast on both surfaces and accent fills: white (or near-white) 2px ring
  + 2px dark gap ("double ring"), 3-4px in TV mode; add a subtle 1.05 scale + shadow on TV focus. Add an on-accent focus
  variant (Resume already does "on-accent focus border": generalise it).
- Effort: small-medium (one token + a shared `FocusRing` component replacing 12+ ad-hoc borders).

### 5. Hierarchy flattened on Home/Detail: everything is a same-size card in a row
- Where: `home.slint` (3362 lines; carousels of `ContinueCard` / posters with identical weight), `detail.slint:218`
  (hero text capped at 650px; 12 `drop-shadow`s app-wide).
- Wrong (verify on screen): identical rails, identical card chrome and metadata lines give no focal point; the one
  primary "continue" action competes with every poster. Hero actions use `hero_control` translucent glass buttons for both
  primary and secondary actions.
- Fix: one dominant element per page (Continue Watching hero larger, with a solid primary Play button; other rows
  visually quieter); make secondary actions outline/ghost and the primary solid accent; vary row density by purpose.
- Effort: medium.

### 6. Unfinished token discipline: hard-coded colours and ~30 fonts/sizes outside the theme
- Where: `player-stats.slint` (20 literal colours), `tracking-account-card.slint` (7), `library.slint:~5` (status pill
  colours `#338543/#2d4277/#717171/#caa320/#842e2f` documented as "in both themes"), `bottomnav.slint:~48`
  (`#000000b3`), `player.slint`, `title-menu.slint`, `update-notice.slint`.
- Wrong: breaks true-black/accent-tinted modes and makes contrast unverifiable. Status colours are also low-saturation
  fills that rely on colour alone (green/red) with white text: Plan to Watch `#717171` + white text is ~4.9:1, but
  On Hold `#caa320` + white is ~2.3:1 (fails).
- Fix: move all literals into `ThemePalette`; give status pills dark text on the yellow, and always keep the text label
  (it exists) so colour-blind users are covered.
- Effort: small-medium.

### 7. Settings is a 3400-line wall; More/Settings index depends on search as its escape
- Where: `settings.slint` (3400 lines), `more.slint:737`, `more-index.slint`. Many `settings_*` colour roles (scope
  chips `scope_synced/local/override`) add per-row badges.
- Wrong (verify): many rows carry a scope badge, an icon, a label, a hint and a control; at desktop widths the two-pane
  works, but each row type has its own height/padding values (36/32px literals dominate). Row rhythm and the badge colours
  compete with the actual setting.
- Fix: unify row height and padding in one `SettingsRow` metric set, show scope badges only on rows that differ from the
  default (or on hover/focus), keep group headings out of the colour budget.
- Effort: medium.

### 8. Interaction states are thin on the non-TV paths
- Where: 105 `accessible-role` vs ~95 TouchAreas in the big pages; hover via per-component `has-hover` washes
  (`hero_control_hover`, `episode_search_hover`, `detail_filter_hover`, `pager_hover`, `calendar_control`...) - dozens of
  near-identical hover colour tokens ("Similar shades stay distinct" per theme.slint's own comment).
- Wrong: states are inconsistent (some hover lifts, some tints, some nothing), there are no pressed states in most places
  (only `accent_pressed`), and the token list (~230 roles) is where inconsistency hides.
- Fix: derive hover/pressed from the base token by one rule (`base.mix(white, 6%)` / `8%`) in one place and delete the
  per-component tokens; consistent 120-160 ms ease-out (use `Anim`).
- Effort: medium; visually low-risk.

### 9. Touch target and density on phone
- Where: `bottomnav.slint:25` 68px bar OK, but home/library icon buttons are 32-36px (`home.slint:852, 2781-2787, 3070,
  3103`), filter pills compact, 12px nav labels.
- Wrong: below the 44-48px target guidance for primary controls on phone (carousel pagers, card menus, search toggle).
- Fix: keep the glyph at 32px but give the hit area 44px (`TouchArea` with padding), hide pagers on touch (swipe works).
- Effort: small.

### 10. Motion: a lot of it, in the right places but undiscoverable policy
- Where: `player.slint` 34 `animate`, `home.slint` 25, `discover.slint` 18, `appwindow.slint` 15; slide/fade page
  transitions use 28% push + fade (documented), and there is a disable switch.
- Wrong: good (respect for motion-off). Risks: slide+fade on every More subpage on desktop may be more than an Operate
  surface needs; entrance fade/rise in Library search and profile Home entry add latency before content is usable.
- Fix: keep durations <=200 ms for in-app navigation, <=300 ms for overlays, never animate layout properties of lists;
  default `reduce motion` from the OS setting where Slint exposes it.
- Effort: small.

## Phone

- Bottom nav: flat, labelled, safe-area aware. Gradient scrim behind it plus transparent mode means labels over bright
  posters rely on the gradient; check 12px `nav_label_inactive #aaa8b6` over `#000000b3` (OK ~9:1 where scrim is solid,
  verify at the 0% fade edge).
- Issues 1, 2, 9 apply most. Card text at 10px is the main complaint; status pills are the only colour on posters.
- Detail hero text width cap 650px is good; on phones check the 12px episode metadata vs 13px.
- Detail tabs/filters (`detail_filter_hover`, `pager_*`) are small touch targets; see issue 9.

## Desktop

- Side rail + two-pane More/Settings at >=900px is solid IA. The index column is fixed at 330px with a blank right
  pane when nothing is selected: consider selecting the first destination or showing a quiet summary instead of an
  empty canvas (empty state is a missed moment).
- Issues 1, 3, 5, 8 apply most. Hover is pointer-only and inconsistent across components; keyboard focus ring needs the
  contrast fix (issue 4). Hover-lift on library cards uses an 8px inset (fine, documented).
- Title bar: Windows keeps native chrome, Linux not checked; nothing to change.

## TV (10-foot UI)

- Scale: TV branches use 16-18px for secondary text (`casting.slint:34` 16px, `calendar.slint:56/61` 17px, Home
  metadata 18px, calendar counts 18px). At 1080p from 3 m the commonly cited floor is ~24px body / 20px minimum
  secondary; 16-18px is too small. Primary text sizes (21-29px) are acceptable; raise the secondary floor to 20px and
  body to 24px.
- Focus: see issue 4. A 2-3px accent ring is the only indicator; use a 4px white ring + scale 1.06 + shadow, and keep the
  focused card fully inside the safe area (clip risk when scaling at row edges).
- Overscan: only platform safe areas are honoured; the docs admit "physical-TV overscan still requires device
  validation". Add an explicit TV content inset (5% horizontal, 3.5% vertical = 96px / 38px at 1080p) as a token applied to
  the page padding, independent of `safe-area-insets`, with a Settings -> Display "Screen margins" slider since Android TV
  reports no overscan reliably. Effort: medium.
- Rail: 224px labelled rail at 18px (`sidenav.slint:148` is a fixed 18px with no TV branch) - make it 22px in TV mode.
- Density: TV reuses desktop information density (episode metadata, stream rows, badges). Drop secondary columns in TV
  mode rather than shrink them (Stream selector 1179 lines, 47 TV branches: spot check).
- Motion: hold-to-seek preview is good; keep card focus animation <=120 ms so D-pad repeat does not queue animations.

## Quick wins (under an hour each)

1. Raise the 10px Home texts to 12-13px (`home.slint` 7 sites) and the 11px calendar texts to 12px.
2. Lighten `text_hint` token to >=4.5:1; check `text_disabled` is used only for disabled.
3. Use `accent_pressed #7c4df0` (or semibold labels) for primary-button fills with white text.
4. Make `focus_ring` white (or high-contrast) and 3px in TV mode; add an on-accent variant.
5. Give the yellow "On Hold" status pill dark text; move the 5 status colours and `player-stats` literals into the theme.
6. Replace the 3px accent side stripe on selected index/sidenav rows with the existing `selection_wash` + weight.
7. Increase 32-36px icon buttons' hit areas to 44px on touch.
8. TV: secondary text floor 20px; `sidenav.slint:148` 18px -> 22px in TV mode.
9. Select a default destination (or show a summary) in the desktop More right pane instead of an empty canvas.
10. Delete the `nav_selected_glow` token/usage if it is only decoration.

## Next step if you want the pictures

Run the app (or the headless `take_snapshot` approach used in `tests/ui_emoji_render.rs`) once memory allows, with the
screens: Home, Detail (series with episodes), Library grid + list, Discover, Player OSD, Settings two-pane, and TV mode
(Settings -> Display -> Interface mode = TV, at 1920x1080), then confirm issues 1, 4, 5, 7 on screen. Save under
`/tmp/claude-1000/nova-design/`.

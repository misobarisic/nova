# My Library — behavior reference

How entries, buckets, episode counts, badges, categories and menus behave.
Buckets, badges and episode counts are computed locally from library entries,
playback progress, cached episodes and a synced viewing-activity checkpoint.
The checkpoint distinguishes an active backlog from a completed show awaiting
return; new metadata alone never starts viewing. Code: `src/app/library.rs`,
`src/app/watch_state.rs`, `src/app/episodes.rs`
(pure helpers, unit-tested in `src/app/tests.rs`), UI in `crates/ui/library.slint`.

## Terms

- **Dated** episode: carries a parseable `YYYY-MM-DD` air date. **Dateless**:
  none (e.g. specials, TBA listings).
- **Released** (`episode_is_out`): air date is today or past — or there is no
  usable date at all (dateless/unparseable count as released: only a *known
  future* date holds an episode back).
- **Unaired**: known air date in the future. Included in the card’s full
  episode total, but excluded from “N left” counts and never auto-marked or
  offered. An unaired tail does not block Completed or the library’s
  watched/unwatched action toggle.
- **Watched**: sticky per-episode flag. Set automatically at ≥ 90% of known
  duration (`WATCHED_FRACTION`) or on natural end, or manually. Once set,
  position/duration are kept so un-toggling restores the resume rail.
- **Resumable**: not watched, position ≥ 10 s (`RESUME_MIN_SECS`), below 90%
  (unknown duration resumes past the 10 s cold-open window).

Confirmed episode aliases are reconciled within the same saved series, so a
device using a Kitsu episode ID and one using its confirmed IMDb ID read the
same completion/resume history. The existing action clocks decide explicit
unwatch and rewatch order, including actions within the same second. Metadata
arrival and startup update local views without creating new watched actions or
rewriting the synced records. Matching season/episode numbers alone is not
evidence; stale or ambiguous alias links are ignored.

## Entries

- **Add**: detail-page bookmark. Stores id, type, name, year, poster/backdrop
  URLs, genres, description, plus empty categories, `Auto` status and an
  added timestamp.
- **Possible duplicates**: adding a different ID with the same name after case/punctuation normalization opens a poster-card dialog. Suggestions include all saved entries of the same media type, irrespective of Library filters; season/cour suffixes remain significant. An identical ID keeps the existing saved/remove behavior. Choose Add anyway, Cancel, or a candidate. Selecting a candidate offers Open details or a move preview. Moving replaces the saved source, preserving categories, manual status and date added, and copies progress using native IDs or current confirmed cross-provider episode aliases, then unique meaningful episode titles with compatible start years (a range such as `2023–2025` matches `2023`). Alias matches work even without the old episode cache; a destination season copies only its confirmed episodes, and conflicting canonical IDs reject title-only fallback. Generic numbering, repeated titles and missing episode metadata remain unmatched and produce an explicit warning before confirmation. Old history, downloads and tracking links remain attached to their original source; destination progress is never overwritten. The preview refreshes when late Detail metadata arrives and is checked again before applying. Library/progress changes use existing sync domains; dialog state is transient.
- **Remove**: library card menu or the same bookmark. Only the entry is
  deleted — progress, season/episode history and Continue-Home removals are
  kept. Re-adding replaces the stored entry in place and refreshes its added
  timestamp, categories and status pin; progress-derived badges
  come back on their own. An open detail modal of that entry flips its
  bookmark off.
- **Several titles**: Select in the card menu (or Space, Ctrl+click,
  Shift+click for a range) marks titles; the selection stays while category,
  filters or search change, and the header counts the titles not shown. Status,
  Watched, Categories and Remove change all of them with one save and one undo.
  Watched skips series without a cached episode list, or without a released
  episode, and says how many. Undo leaves a title alone whose status or
  categories changed again meanwhile.
- **Pick for me**: suggests one random title from the library that fits the
  chosen type, longest running time (the limit itself still fits; a series
  counts by its episode length) and genre, by default only unfinished ones.
  No title repeats until all fitting ones were shown; changing a choice starts
  over. With a length chosen, titles of unknown length are left out and
  counted. Nothing is fetched except a missing poster.
- **Order**: Recently added (newest first) by default, with Last watched,
  Title and Release year alternatives, chosen from the sort pill's menu (as in
  Nova Reader). Each sort has a natural direction (Title A→Z, the others newest
  first) and Descending/Ascending flips it; under Last watched, titles never
  played stay last in both directions. Last watched uses the newest playback
  history time of the title's episodes (or a record's last edit when it has no
  history). Sort and direction are in-session view state, like before. Title
  search combines with the category filter. Actions resolve against this same
  filtered/sorted view.
- **Storage**: JSON `library` key in redb, synced per entry (`library`
  domain). Missing/corrupt reads as empty.
- **Repair**: entries saved without a media type (older imports) match no meta
  resource and rendered as blank cards. Opening My Library asks meta addons for
  such an ID as a movie, then as a series; the first response naming that exact
  ID supplies the type and fills only empty fields. If the typed entry already
  exists, the untyped duplicate is removed. Metadata responses also fill an
  entry's empty name or poster, never replacing saved text.
- **Opening** an entry shows the detail modal; reopening the same entry
  restores its tab/season/filter choices, starting at the top without
  restoring keyboard focus or scroll position. Entering the page always
  prefetches episode metadata (not gated by the Discover prefetch toggle).

## Automatic buckets (the filter bar)

Specials (explicit season 0 metadata) are excluded from viewing progress by
default, including existing installations. Settings → Display → Include specials
in progress changes the profile default. Detail → Library options → Progress
options offers Use global specials preference / Exclude / Include for that show.
While the effective preference includes specials, episode and season options
offer Exclude from progress / Include in progress. The backend also enforces
this gate for stale menus. Restore all episode and season exclusions remains
available from Progress options; exclusions are retained while specials are off.

The same scope controls completion, remaining/unaired and watched/total counts,
automatic Continue Watching and next-episode targets, Upcoming, Calendar and
release reminders/exports. Excluded episodes remain visible and manually
playable, with their real watched/resume history intact. Their presence never
creates synthetic watched records or tracker progress. Ignored specials have a
separate “1 special” / “3 specials” caption once the main show is caught up; it
counts released specials not yet watched and disappears when they all are. New
regular episodes still reopen a
completed show. Unknown seasons are not inferred to be specials from their ID,
title or missing date. Per-show exclusions use source episode IDs and explicit
season numbers; an explicitly included episode may override an excluded season.

`include_specials_in_progress` and `title_progress` live in the existing
profile-scoped settings JSON and settings sync domain, including backups and
device overrides. They do not change the sync wire schema or watched records.

The horizontal pill order is fixed: **All, Watching, New episodes, Completed,
On Hold, Dropped, Plan to Watch**, then user categories. Labels are localized.
The New episodes filter uses `builtin:new_episodes`, keeping existing user
categories called “New episodes” independently selectable; other bucket values
retain their English identifiers.

| Bucket | Rule |
|---|---|
| Plan to Watch | No progress record at all, or an explicit **Mark as Plan to Watch** pin. The manual option preserves existing playback progress and history. |
| Watching | A started, incomplete viewing run, including its next unstarted episode. Legacy backlogs without a checkpoint conservatively stay here. |
| New episodes | Previously completed (or explicitly awaiting return), with dated released episodes outstanding, without resumed meaningful playback. |
| Completed | **All known dated, released episodes watched**, without unfinished meaningful playback in the known list. Future episodes and untouched dateless extras do not block it. A dateless-only list completes only when every known episode is watched. Establishing series completion needs a cached episode list; an existing checkpoint survives missing metadata. A movie completes from its own watched playback record, without episode metadata. The show need not have ended. |
| On Hold / Dropped | Pinned manually per entry (card menu → status); overrides the derived bucket. Back-to-automatic clears any manual pin. |

Every built-in bucket may also be pinned explicitly through **Change status**.
**Back to automatic** clears the pin and uses the rules above. A status pin never
marks episodes watched or edits their saved positions/history.

Pinned entries appear only under their chosen status filter. A pin replaces the
card’s status pill, while resume text and the watched/total rail remain derived
from progress.

Movies use their native `id\x01id` playback record for completion and the
watched/unwatched action. A watched movie belongs to Completed and has no
episode rail or redundant Seen badge. Manual status pins still apply.

## Returning shows and Home

Completing the available episodes checkpoints `AwaitingReturn`. A future
announcement leaves Completed intact and appears in Upcoming; a released
unwatched episode moves the show to New episodes. Opening details or streams
and short playback below 10 seconds do not start a new viewing run. Meaningful
progress switches the phase to Active and the bucket to Watching; finishing
one episode leaves an existing backlog active. Manual watch/unwatch actions
reconcile the same checkpoint, atomically with progress persistence.

Home separates active Continue Watching from New episodes. The latter has one
card per title, targets the earliest available unwatched episode, counts all
available releases, and sorts by the newest outstanding release date. Each
section has its own See all grid, keyboard route and removal behavior. New
episodes removal hides the current episode-ID batch until a different episode
becomes available, independently of Continue Watching removal. On Hold and
Dropped titles appear in neither viewing rail nor Upcoming. Manually pinned
Plan to Watch and Completed titles also stay out of those Home rows. Watching
and New episodes pins retain active-viewing eligibility. Their resume positions
remain available in Detail; choose Back to automatic to restore progress-based
placement. Manual pins persist and sync until explicitly changed.
Explicit release-reminder subscriptions still refresh metadata for planned
or explicitly Completed shows, including Android background delivery.

`viewing_activity:v1` and `new_episodes_hidden:v1` are JSON snapshots with
per-title sync records in `viewing_activity` and `new_episodes_hidden`. Activity
is retained with history after library removal. Migration checkpoints existing
completed entries, but cannot reconstruct a completion that occurred before
new episodes were already present. For watched series with an unstarted backlog,
**Wait for new episodes** ends the active run without changing watched flags;
**Resume watching** reactivates it. These actions are available in Library and
Detail and preserve manual pins. All availability uses the existing UTC-day
convention and refreshes at the day boundary while the app remains open.

Settings → Home can reorder, hide, remove or restore New episodes. Legacy
layouts get it between Continue Watching and Upcoming; explicitly customized
`home_rows` layouts retain their exact selection and can add it through the
built-in picker. Older clients keep their previous UI and do not interpret the
new activity domains. External tracking statuses remain independent.

## Card anatomy: status, watched/total rail and resume text

Cards show the localized bucket as an artwork pill, an overflow button, a
single-line title, year/type metadata and optional playback text. The small
rail and “watched / total” count appear only when at least one known episode
is marked watched. The total includes the cached list within the effective
progress scope (including dateless and announced episodes); partial playback and stale progress for
unknown episode IDs do not inflate the count. Movies and unknown totals have
no episode rail. Completed series can have an incomplete rail when future or dateless episodes remain.

The **playback text** below still counts dated, released episodes only;
dateless episodes do not feed “N left” and unaired ones are tallied separately.
Resume (latest-updated resumable position) beats that text count.

| Situation | Badge | Bucket |
|---|---|---|
| Fresh series, nothing watched | (none — no noise) | Plan to Watch |
| Partially watched active run | `N left` (+ `· M unaired`) | Watching |
| Previously completed, new releases unstarted | `N left` (+ tail) | New episodes |
| Mid-episode (resume available) | `▶ Resume <Title>` (+ tail) | Watching |
| All dated released watched, unaired tail | `Caught up · N unaired` | Completed |
| All dated watched, untouched dateless pending, no tail | `Caught up` | Completed |
| All dated watched, started dateless episode | `▶ Resume <Title>` | Watching |
| Everything watched, nothing unaired | (none — status and full rail) | Completed |
| Nothing dated released, unaired known | `N unaired` | Plan to Watch if untouched, else Watching |
| Only untouched dateless episodes | (none) | Plan to Watch |
| Started dateless-only list | `▶ Resume <Title>` | Watching |
| No episode list cached, resume exists | `▶ Resume` | Watching |
| No series episode list cached, something watched | (none) | Watching unless an existing completion checkpoint applies |
| Movie in progress | `▶ Resume` | Watching |
| Movie watched | (none — Completed status pill) | Completed |
| Movie untouched | (none) | Plan to Watch |
| Any manual status pin | playback text as derived | under the pin |

A single-episode toggle *can* mark an unaired episode watched; once every
known episode is (however it got there), the series completes and the badge
goes silent.


## Card menu

The card’s overflow button opens a native popup on desktop and the page-level
bottom sheet on touch. Desktop right-click also pops the menu at the cursor;
touch hold or right-click opens the same bottom sheet, whose Cancel row closes it.
Rows: **Open** (same as tapping the card), **Mark watched / Mark unwatched**
(label flips with state), **Change status**, **Wait for new episodes / Resume watching** (when
applicable), **Remove from library**. All indices resolve against the
currently filtered/sorted view. Change status opens a second menu with **Mark as
watching / Mark as Plan to Watch / Mark as completed / Mark as new episodes /
Mark on hold / Mark dropped / Back to automatic**. Detail uses the same picker.
A touch sheet closes if a background refresh
replaces its row, preventing its old index from acting on a different show.

## Marking rules

- Bulk mark-watched (series, season, this-and-previous) touches **released**
  episodes only — dateless count as released, unaired are skipped (they
  surface on Home → Upcoming).
- Marking unwatched clears the flag *and* the saved position (back to
  fresh) on every record it touches, and stamps an explicit unwatch intent
  for the sync merge. Library "mark unwatched" touches everything, unaired
  records included.
- Single-episode toggle/mark hits any episode, aired or not.
- "Clear resume position" zeroes the position but keeps a watched flag.
- Marking watched triggers auto-delete of that episode's downloads when
  enabled in Settings → Downloads.
- Every change persists progress and refreshes badges in place (posters keep
  loading), plus Home rows and category filters.
- Library and history edits reserve bounded writer capacity before changing the
  saved view. A full or failed writer rejects new edits through the storage
  failure diagnostic; the previous saved view stays unchanged. Admitted manual
  watched/unwatched transitions retain their order, including during retry.
  Player telemetry and close handling continue when a checkpoint is rejected.

## User categories

- Created/renamed/removed in Settings → Categories. Names are trimmed;
  built-in bucket names are reserved and rejected.
- Assigned in the detail-page picker (tag button, visible for library entries
  once at least one user category exists), with an assignment-count badge.
- Filtering uses the same horizontal pill rail as the automatic buckets
  (localized labels / stored English bucket identifiers).
- Deleting a category strips it from every entry; if it was the active
  filter, the filter resets to All.

## Grid & navigation

- Scrolling down moves the title, item count and description out of view.
  Search, category filters, sorting and grid/list controls move to the top
  and stay pinned; returning to the top restores the hero. A fixed scroll
  viewport and header placeholder avoid touch-scroll jitter.
- My Library uses Slint's native Flickable engine, like Home, for touch/mouse
  drags, release momentum, gesture cancellation and smooth wheel scrolling.
  There is no Library-specific velocity cap, damping or wheel multiplier.
  The wrapper mirrors native offsets into retained page state without
  cancelling momentum; keyboard navigation, filter changes and restoration
  can still stop or reposition the viewport.
- Search opens/closes with the same expansion and fade durations as Detail’s
  episode search. Focus moves into the input after 80 ms; motion-disabled
  settings make the expansion immediate. On narrow screens the field opens
  on its own row below the sort/view/search-icon row; wide layouts keep it
  above the filters.
- Category/saved-collection pills and Grid/List selection use 140 ms control
  feedback; pill fill, border, text colour and weight crossfade without moving
  the hitbox. Search/Close icons crossfade independently of the field reveal.
  These follow Enable animations; hover/press fades separately follow Hover
  effects. Selection, filtering, focus and layout changes remain immediate.
- A pending filter/search/sort hides its previous cards immediately while
  retaining their artwork for reuse. A spinner replaces the stale grid until
  the latest request publishes; the incoming results fade and rise using
  Search's transition durations. Filter controls remain usable, rapid changes
  keep the grid hidden until the newest result arrives, and poster updates do
  not replay the entrance. Disabling animations or page transitions settles
  the reveal immediately. Empty hints appear only after the request finishes.
- Column floor comes from Settings → Display (min columns), applied live.
  Grid/list selection, search visibility/query and sort order survive detail
  navigation in AppWindow; these controls do not add persisted settings.
- Posters paint from the decoded cache, placeholders until loaded.
  Viewport changes are coalesced over 32 ms, including the final stationary
  position and short scrolls. Only visible/preload rows start image work, with
  at most four Library network requests at once. Decoded rows paint immediately;
  two separate disk-only lanes restore stored posters while network requests
  are busy. Distant textures are released.
  Badge/progress updates patch rows in place — no model rebuild, so loading
  posters are never interrupted. If progress changes filter membership, the
  model is rebuilt so displayed indices keep matching the visible entries.
- Filter/search/sort changes use a coalesced profile-owned worker. A compact
  index reuses derived status, counts and grouping without reopening episode
  metadata on each selection. Library/progress/metadata/policy changes, a new
  local day or a changed smart rule invalidate it; stale results cannot replace
  a newer selection. Existing posters remain painted during preparation.
  The grid keeps lightweight row geometry for the full result but constructs
  card contents only near the viewport, avoiding a full library of menus and
  text controls on every filter change.
- Backing out of an entry restores the absolute scroll offset; a fully hidden
  focused card is revealed, a partially visible one is left alone.
- Keyboard zones cover page navigation, saved-collection/category filters,
  the sort/view/search toolbar, and the grid on desktop and TV. Desktop Tab /
  Shift+Tab reaches the toolbar; Ctrl+F explicitly opens and focuses search,
  including while the saved-collection rail owns focus. Returning from Detail
  retains query/card state without opening the editor or keyboard.
- Empty-hint text when there are no entries (or none pass the filter).

## Detail interplay

- Season cards show ✓ + watched fraction over **all** known season episodes
  (unaired included), so a currently airing season never reads full.
- Episode rows show per-episode ✓, resume rails and air dates; bulk
  watched-toggles there skip unaired, single toggles don't.

## Sync

Entries sync whole (assignments and status pins ride along), progress and
category names sync as their own domains, and the bucket/badge/checkmark
trio is re-derived from them on every device, so two devices with the same
records always agree.

Settings → Integrations can connect a Stremio account and preview the initial merge
of both libraries before starting two-way membership and watch-progress sync.
Removing membership keeps watch history; Nova's categories and manual status
pins stay within Nova's device mesh and are not written to Stremio. Progress
uses exact identities or confirmed episode mappings, with unsupported or
ambiguous coverage left pending. See [Stremio sync](stremio-sync.md).

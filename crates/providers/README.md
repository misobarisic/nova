# Content providers

Nova runs locally installed JavaScript ZIP addons. AniKoto, Re:ANIME and Supernova source
packages are maintained in the separate `nova-addons` repository. Import a ZIP
in Settings → Addons to install it on this device. The `nova-provider://<id>`
transport adapts normalized output to the existing Stremio parser, so library,
progress, metadata, downloads and sync retain their ordinary paths. A synced
addon record automatically fetches its validated ZIP from a paired device when
the archive is missing locally; see [addon packages](../../docs/addon-packages.md).

The normal Configure gear opens a sheet with independent Streams and Metadata
switches. Metadata includes catalog browsing and search; disabling it preserves
internal source lookups needed to resolve streams against another addon’s IDs.
Both switches default on for older installs. With both off the addon remains
installed but advertises no capabilities or catalogs. Choices live in the
existing addon JSON record and sync with that addon; source refreshes preserve
them and the transport URL remains unchanged. External Stremio configuration
continues to use the addon’s own website and install URL.

The Yuzono Android extensions contain Kotlin code for Aniyomi's APIs. Adding a
source here means porting its requests and parsing to Nova's JavaScript API.
This version loads bounded, explicitly imported ZIP packages.

## Re:ANIME

The ZIP in `../nova-addons/addons/reanime` independently ports Yuzono's ReAnime
source: popular/latest/search JSON catalogs, details, available episodes, explicit
MAL/AniList/IMDb IDs, sub/dub FlixCloud servers and deferred fresh-token resolution.
It uses the generic Streams/Metadata switches, enrichment and conservative episode
mapper. Version 0.1.2 discovers up to six family inventories through at most two
bounded searches and same-family prequel/sequel entries, prioritizing the requested
season before the detail-fetch cap. Explicit source season labels supplement
translated titles. Appended rows beyond a declared regular count stay playable
natively but are excluded from canonical regular-episode sequences. Matching IMDb
show IDs may connect alternate title names without bypassing season/count proof;
conflicting IDs never match. QuickJS/source-shaped regressions are in
`src/reanime_tests.rs`, using `test-fixtures/addons/reanime` snapshots. Native IDs use `reanime:<slug>` and `reanime:ep:<encoded slug/number>`;
rotating embed/server IDs never become watched-history identities.

FlixCloud extraction uses Yuzono's external `enc-dec.app` service for token,
stream and master-playlist decoding. A package must declare
`permissions.flixcloudPlayback: true` and its HTTPS domain permissions to return
`hlsProxy: {mask: [16 bytes], wPayload: "..."}` from `resolveStream`. Ordinary
stream validation runs before the host replaces the remote URL with a random
loopback capability. Discovery cannot create relays. `hls_proxy.rs` rewrites
playlists, keys and initialization maps; strips PNG/WebP wrappers and XOR-decodes
segments; applies byte ranges after decoding; and pins public DNS on every
outbound request/redirect. Decoder playlist links retain their original CDN base.
Only registered resource indexes can be fetched. No arbitrary URL query API,
filesystem access or site-script execution is exposed. Relays retain at most
4096 resources, allow four sessions and four concurrent readers per session,
cap bodies at 16 MiB, and expire after ten idle minutes or six hours. Selection
cancellation revokes them. URLs/context/masks remain memory-only and resolved
playback is marked private. Direct MKV preparation, fonts and chapter markers are
not included. This ZIP needs a runtime with the relay support.

Run source fixtures with `node --test ../nova-addons/addons/reanime/fixtures/provider.test.cjs`
and relay tests with `cargo test -p nova-providers --lib hls_proxy`.
The ignored live relay regression accepts a freshly resolved stream JSON path in
`NOVA_REANIME_LIVE_INPUT` and the actual ZIP in `NOVA_REANIME_LIVE_PACKAGE`,
so its network permissions match the delivered addon rather than a test allowlist.
Set `NOVA_REANIME_MPV` to an mpv executable to also verify playback through the
relay. Signed responses never enter the repository.

## Supernova

`nova-provider://supernova` becomes available after importing its ZIP package.
Use its normal Configure gear to select sources you may use. Nyaa, AnimeTosho, The Pirate Bay / APIBay and
Knaben are initially off. Its stream-only manifest adds neither catalogs nor metadata and never
changes a title's library, tracking or episode identity. Its declared `logo.jpg`
is loaded through the shared image pipeline using a local provider asset URI;
Addon logos work offline on desktop and Android.

Discovery runs on-device in QuickJS. Nyaa and AnimeTosho adapters port Comet's
broad title queries and request/parsing approach: unfiltered Nyaa HTML and
AnimeTosho Torznab XML, with the main-site JSON feed as a fallback. The Pirate
Bay / APIBay supplies movie/TV JSON (the stored `sources.apibay` key is preserved).
Knaben uses its public v2 GET search API directly on-device; no StremThru
server or account is required. Knaben hashes use the HTTPS metainfo mirror and
the same exact file proof as other sources. Zero-seeder Knaben inventory is
included for TorBox checks; listing or peer counts alone never prove playback.
StremThru ports Comet's Torznab discovery adapter, using the public default
instance or a configured HTTPS StremThru URL. Confirmed IMDb IDs use IMDb
search; other IDs use the officially supported title/year search without
inventing an IMDb mapping. Safe indexer labels retain provenance such as
`StremThru|Knaben`. No StremThru account, debrid mutation or playback proxy is
used; hash metainfo and exact file proofs remain required.
Each source has at most two query variants; advertised
pagination is capped at six canonical-title pages and two episode-variant pages.
Native GET batches run at most three requests concurrently. Three-second
request limits and optional-stage deadlines preserve partial results within a
20-second lookup budget. Up to 300 ranked candidates are retained per wave.
First-page availability is checked before deeper source pages; only new hashes
reach TorBox in waves of up to three 50-hash batches, within a 48-request ceiling.
Each availability operation proves and formats each returned candidate once,
reusing both successful and rejected proofs across progressive batch snapshots. The display remains
capped at 50 rows.

Sort order offers cached status, resolution, size, season packs, Number of seeds
(reported seed counts) and subtitle language, with movable priority and
independent high/low direction. Capable Supernova packages inherit Nova's
effective profile/device stream filters, language/codec preferences and sort order.
The same Rust policy filters discovery candidates and proved TorBox/P2P rows,
then compares every configured criterion before the 50-row cap. Cached status,
resolution, size, season packs, seeds, audio, codec and subtitle language can all
move in the shared order with independent direction; addon-local sorting does
not add hidden secondary criteria. Audio before codec is the default only.
Unknown candidates can reach file inspection; final rows obey the selected
unknown-metadata policy. Audio and codec requirements are independent, and
explicit codec exclusions win. The addon configuration replaces duplicate
quality/language/codec/sort controls with a read-only Settings reference and
current policy summary; credentials, sources, minimum seeds and playback mode
remain addon-owned. Unknown values stay last; stable IDs break ties.
`sort.order` is
one ordinary persisted and synced plugin field, with no separate storage key.
Older Supernova packages receive compatible shared sort order/directions,
audio/subtitle/codec preferences and neutral quality values only in the
invocation snapshot; the app still enforces complete
rules. Hosts without the new capability retain the package's legacy controls.
Search metadata is cached locally for a day; partial failures and empty results
get a short retry TTL, and empty failed searches are not cached. Source access
can change or fail independently; no anti-bot bypass or background catalog exists.

Matching requires the title and movie year/confirmed IMDb ID, or a compatible
series inventory. Canonical title parsing keeps numeric sequels distinct and
separates title numbers from episode ranges. Season packs may reach inspection;
playback still requires exactly one file proving the requested episode. Anime
absolute numbering requires Nova's verified alignment. Wrong episodes, samples,
ambiguous videos and unsupported hashes are omitted. Before emitting P2P, up to
six unverified candidates per lookup fetch bounded metainfo; subsequent cache
hits retry remaining files without extending the original discovery expiry.
`torrent_metadata.rs` hashes the original v1 info dictionary and returns original
file indexes. JS verifies the hash and selects one matching video; bare episode
filenames also require a verified torrent root/container identifying the series.
It never asks the playback engine to guess the largest file. Conservative
matching may omit valid releases, especially differently titled editions and
later-season releases containing a year different from the series metadata.
Seeder counts are upstream reports. Reused direct-P2P discovery rows explicitly identify
cached discovery and unverified peer availability; cached TorBox rows omit seed/peer counts; TorBox availability is still
checked independently of that discovery cache. Nonempty, warning-free verified
stream lists have a separate cache lasting up to 15 minutes for the exact lookup and source/
quality/playback configuration, so reopening the same episode avoids HTTP.
The final-list cache never retains empty or error responses. This cache contains only P2P
file proofs and owned resolver tokens; choosing TorBox still checks availability
and requests a fresh playback link. Expiry, the shared TTL/LRU budget, settings
changes, Clear plugin cache and periodic garbage collection bound its lifetime.
Verified lists and normalized discovery/evidence metadata persist in the OS cache
directory (`~/.cache/nova/plugins/cache-v1.json` on Linux with the default XDG
layout; Android app cache storage), so restarting Nova can reuse unexpired results.
The result-list expiry never extends discovery expiry. Missing P2P file proofs
keep the list out of this cache so reopening can retry the next bounded set.
Trusted provider result envelopes may mark `cacheHit: true`; the host exposes this as response-only `novaCacheHit`. Together with typed app-cache deliveries this promotes cached owners in the All filter, without inspecting provider names or display strings. The discovery-metadata and verified-list entries remain independent.

AnimeTosho optionally supplies selected-file track metadata through its documented torrent/file JSON API. The torrent hash, unique basename and byte size, torrent ID and file ID must match before ffprobe audio/subtitle languages, video codec, audio codecs and channels are used. Base rows publish before at most three probes (six spare GETs, up to 2.8 seconds within the existing operation deadline/request budget). Failures preserve playable rows. Successful normalized probes are cached for 24 hours; missing metadata gets a 60-second retry TTL. The selected episode is never assigned languages from the whole pack. Confirmed metadata overrides conflicting filenames, including explicitly unspecified languages/codecs. Uploader descriptions and filename labels remain release-level hints rather than proof of selected-file tracks. Rich rows keep quality/codec, audio, source and separate audio/subtitle language lines; the selected filename is last, release groups stay out of the codec line, and TorBox-cached rows omit peer counts.

Release evidence is shared across source adapters: `evidence.js` recognizes labelled
audio/subtitle inventories, Markdown/HTML tables, MediaInfo sections, and bounded
encode specifications. `enrichment.js` applies normalized facts to ranking and rich
rows, with selected-file probes taking per-field precedence. Conflicting codecs,
resolution or release-source claims remain unknown; plot text, categories, links
and comments do not establish track languages. Unsupported names in a clearly
delimited language list do not discard its recognized languages. Raw descriptions
and their links are never retained. Normalized source evidence and validated numeric
detail references may accompany the existing discovery records.

Nyaa stores its source-owned view ID and optionally reads `#torrent-description`,
requiring the returned page's ID, infohash and magnet to match. AnimeTosho's native
Nyaa references use this path only when Nyaa is enabled; its selected-file ffprobe
path remains separate. Knaben uses a returned description when present. StremThru
uses feed descriptions and typed audio/codec/resolution attributes, leaving its
ambiguous general language attribute unused. The Pirate Bay / APIBay optionally
reads `t.php?id=...` and accepts a description only with matching ID and infohash;
this is best effort (the live endpoint returned 403 during validation). No external
article, uploader information, comment or image links are crawled.

At most six optional detail GETs share the existing 48-request ceiling per lookup,
with 1-second request timeouts and 2.2-second wave deadlines inside the operation
deadline. Available cached TorBox rows publish before detail upgrades; metadata
changes retain row identities. Detail failures do not suppress streams. Normalized
detail facts use persistent TTL/LRU caching for 24 hours (60 seconds for misses);
settings edits and cache clearing retain the existing generation guards. Discovery
and final-list recipe versions change so older entries cannot mask newly available
enrichment.

Direct P2P uses the existing torrent engine and its P2P setting. The optional
TorBox preferred/cached-only modes require a configured key. Lookup only checks
availability; it never creates a torrent. A selected TorBox row rechecks current
settings/cache, reuses a verified account torrent or creates with
`add_only_if_cached=true` and `seed=3`, verifies the unique video against the
account file list, then requests a fresh link. TorBox file IDs are separate from
P2P indexes. Missing keys, uncached or ambiguous files, account errors and rate
limits never silently start an uncached transfer or substitute another video.
The existing playback token, addon revision and settings generation reject
stale completions after Back, suspend, replacement or configuration edits.

The API key is an ordinary persisted and synced preference, masked in the
sheet. TorBox's documented `requestdl` token parameter is used only internally;
request URLs, credentials and expiring playback URLs never enter discovery
records, resolver tokens or logs. Resolve errors shown in Nova use fixed text.
TorBox also returns credential-bearing CDN links. A manifest-declared exception
permits those links only at the final resolver boundary, for the declared HTTPS
CDN policy, path and matching credential parameter. Supernova currently opts
into `domains: ["*"]` for HTTP and final playback, allowing all public domains
as requested. Other providers retain their existing domain allowlists. Nova
passes credential-bearing links to in-app playback
only; external-player preferences and Android external fallbacks do not receive
them. The link is retained in memory for playback/recovery and never saved or
synced. Other stream fields and ordinary lookup rows still reject credentials.
No live credentials belong in fixtures; ignored live tests read a temporary
key file and prohibit POST requests.

`plugin_settings` sync uses independent `plugin/field` records and tombstones,
retaining unknown plugin IDs/fields. Operation snapshots include only fields
declared by the installed schema, so large future settings do not prevent older
providers from running. Disable/removal preserves settings.
The gear offers a separate confirmed **Remove configuration everywhere**
action and **Clear plugin cache**. Cache JSON lives locally in the OS cache directory, with a 20 MiB logical
budget, 1024 records and a 1 MiB entry limit; retained `plugin_cache:v1` database
entries migrate to the cache file. Android Settings → App info → Clear cache
can remove these disposable files without deleting preferences. Cache
clearing preserves preferences, images and torrent downloads.
Successful clearing invalidates in-flight cache operations, preventing old
searches from repopulating it. Startup restores retained unfamiliar sync records
before seeding settings, including unknown fields and deletion tombstones.

The package manifest declares thirteen source/debrid scripts in evaluation order.
`supernova_tests.rs` uses real QuickJS/parsers with deterministic HTTP fixtures;
`supernova_live_tests.rs` is explicitly ignored in normal test runs. Test-only
source snapshots live in `test-fixtures/addons/`; production notices and licenses
live in the separate source checkout and travel in each ZIP.

The generic `plugin_settings::cache_gc(now)` maintenance hook removes expired,
invalid, over-budget and obsolete-settings entries, then atomically persists
what remains. It also collects disk entries already expired by a cache read;
a failed write restores the previous in-memory cache. A periodic maintenance
worker uses this hook without changing settings generations, preferences or other
caches.

## Generic plugin services

Normalized streams choose exactly one direct URL, v1 hash/file index or owned
`resolver: { provider_id, token }`. The Stremio adapter maps resolver selections
to the Nova-only `novaResolver` extra; ordinary remote addons cannot use it to
invoke another provider. Movie contextual lookups omit season/episode; series
lookups require both. Resolver operations receive a new immutable settings
snapshot and return a validated direct stream.

`configuration` in the plugin manifest describes boolean, string, secret,
integer, choice, sort-order and ordered-choices controls with typed defaults/options/bounds. Nova renders
the schema using its existing controls, saves text with Enter or Save, and
validates each explicit update. Unknown persisted fields survive unchanged.

Optional `collection`/`item` metadata groups boolean controllers and their
associated URL or secret into configured-item lists with predefined Add pickers.
`member` controllers describe sources; `enabled` controllers describe accounts,
which remain listed when disabled but retain a key. Editors are keyed by the
declared controller, so matching item names in different groups cannot collide.
Removal disables a source while preserving its URL; account removal explicitly
clears its declared secret before disabling it. One secret per item is supported. The generic `sort-order` field type validates a
complete unique priority list and applies move/direction actions against the
latest snapshot before persisting the whole field. Valid legacy orders retain their existing priorities/directions and append new criteria. The generic `ordered-choices` field supports Add/Up/Down/Remove for a unique subset of predefined choices; Supernova uses audio languages (`language.prefs`, retained legacy key), subtitle languages (`subtitle.prefs`) and video codecs (`codec.prefs`), all neutral when empty. Empty/missing evidence stays last. Explicit audio and subtitle labels are parsed separately; generic Multi/Dual/Subs categories never invent a track language.
Legacy language/codec/sort values remain stored for older hosts; capable Supernova
invocations use Nova's shared preferences instead, without rewriting those keys.
Supernova uses these generic lists for torrent sources and debrid providers;
TorBox is the sole predefined debrid provider initially. Existing flat keys and
sync records are unchanged.

```js
JSON.parse(nova.http.request(JSON.stringify({
  method: "GET", url: "https://allowed.example/feed", timeoutMs: 1500,
}))); // status + body (text), or an independent error
// responseType: "binary" returns bodyBase64 instead, for torrent metainfo.
JSON.parse(nova.http.batch(JSON.stringify([{method: "GET", url: "https://allowed.example/feed"}])));
// Completion callbacks run on the invoking QuickJS worker, in completion order;
// the returned array still follows request order. Up to three GETs per batch.
JSON.parse(nova.http.batchEach(JSON.stringify(requests), (index, responseJson) => {
  const response = JSON.parse(responseJson);
}));
// Stream operations may publish bounded replacement snapshots before returning.
// Each row needs a stable unique ID; send the whole current list, not a delta.
nova.streams.publish(JSON.stringify(streams));
// POST requires permissions.httpPost, with body.type text/json/urlencoded/multipart.
JSON.parse(nova.xml.select(xml, "item", JSON.stringify({title: {selector: "title"}})));
// value: "attributes" returns a JSON array of matching sibling attribute maps.
// It keeps Torznab name/value fields associated with their owning item.
JSON.parse(nova.torrent.inspect(base64Metainfo)); // verified infoHash + original files/indexes
JSON.parse(nova.settings.get("quality.preferred")); // frozen operation snapshot
nova.settings.set("quality.preferred", JSON.stringify("1080p"));
nova.settings.remove("quality.preferred");
nova.cache.set("lookup:v1:opaque-digest", JSON.stringify(result), 86400);
JSON.parse(nova.cache.get("lookup:v1:opaque-digest") || "null");
nova.cache.remove("lookup:v1:opaque-digest");
// Same scope, TTL and stale-operation validation, with no disk writes:
nova.cache.setMemory("results:v1:opaque-digest", JSON.stringify(streams), 900);
JSON.parse(nova.cache.getMemory("results:v1:opaque-digest") || "null");
nova.cache.removeMemory("results:v1:opaque-digest");
```

HTTP revalidates and pins public DNS for each target. Bearer requests and POST
cannot redirect to another origin. Methods/bodies, aggregate bytes and requests,
DNS/redirect/read time, XML entities/depth/items and torrent nodes/paths/pieces
are bounded. Optional cache failures do not fail searches; settings edits are
acknowledged only after durable persistence. Cache reads/writes compare the
captured generation atomically; remote projection and local edits share the
same service mutation lock.

Stream publications use the same owner, payload and credential validation as the
final response, with at most 16 snapshots per operation. The media transport
forwards validated lists to the app, which replaces that owner's rows while
retaining other addons and keeps its spinner until the final response. Stable
SHA-256 identities preserve keyboard selection through reordered lists; only
newly visible IDs animate. Ordinary remote addons still return one final list.
Batch waits credit only the invoking thread's blocked time, so JavaScript
completion callbacks remain subject to the configured script-processing budget.

## Files and interface

- `src/models.rs` / `src/ids.rs`: normalized provider models and typed external IDs.
- `src/registry.rs`: installed package snapshots, generic JS provider adapter,
  source ownership, and `nova-provider://<provider-id>` protocol dispatch.
- `src/runtime.rs` / `src/host.rs`: QuickJS capabilities, HTTP policy, DNS
  validation/pinning, and bounded shared session storage.
- `src/metadata.rs`: installed-addon metadata broker, ID connections, enrichment,
  provenance, and session caching. Transport is injected by `nova-media`.
- `src/sequence.rs` / `src/matching.rs`: provider-neutral candidate matching and
  forward/reverse episode alignment.
- `src/stremio.rs`: Stremio normalization, including typed identity claims.
- `src/package.rs`: bounded ZIP parser and package identity validation.
- `test-fixtures/addons/`: test-only source snapshots and HTTP fixtures.

Invoke providers on background workers. A source exposes
`globalThis.novaProvider.handle(request)` and returns a JSON-compatible value:

```js
{ op: "catalog", catalogId: "anikoto.popular", extra: { skip: "0" } }
{ op: "catalog", catalogId: "anikoto.search", extra: { search: "title", skip: "0" } }
{ op: "details", sourceId: "opaque-source-id" }
{ op: "streams", episodeId: "ep:opaque-episode-id" }
{ op: "lookupStreams", lookup: { mediaId: "tt5095466", mediaType: "series", title: "The Asterisk War", year: "2015", season: 1, episode: 13, absoluteEpisode: 13, seasonEpisodeCount: 24, seriesEpisodeCount: 24, episodeTitle: "Divine Revelations", released: "2016-04-02" } }
```

Catalogs return `MediaItem[]`; details return `{ media: MediaItem, episodes:
Episode[], enrichment?: EnrichmentResult }`; streams return `ProviderStream[]`.
Normalized models use snake case, while host-service requests use camel case.
Persisted provider IDs remain `provider_id:source_id`. AniKoto episodes encode
show path and native episode number; expiring server tokens are fetched only
at playback time. Descriptors/catalogs come from the addon manifest.
`capabilities.contextualStreams` enables the contextual `resolve/series/...`
transport, rather than app code checking a particular provider name.
`capabilities.streamPreferences` opts a source into an immutable
`request.streamPreferences` containing resolved `StreamFilterRules`. The app
supplies the owning profile's effective device overrides, including unsaved
active UI edits; retained requests cannot inherit another owner's preferences.
The registry rejects changed-policy final and progressive responses. This
context is ephemeral and never enters synced plugin configuration. Runtime
disk and memory cache keys include the effective policy; unrelated addons keep
their existing cache namespace. Source code can pass evidence-backed facts to
the shared policy without reproducing its filtering semantics:

```js
const facts = JSON.stringify({height:1080,bytes:800000000,codec:"hevc",audio_languages:["ja","en"],subtitle_languages:["hr"],cached:true,season_pack:false,seeders:null});
nova.streamPreferences.accepts(facts, false); // candidate; allow missing facts until inspection
nova.streamPreferences.accepts(facts, true);  // final stream; enforce retain_unknown
nova.streamPreferences.compare(facts, otherFacts); // negative / zero / positive, complete shared sort
JSON.parse(nova.streamPreferences.sort(JSON.stringify([
    {id:"stable-source-id",facts:JSON.parse(facts)},
]))); // ordered source indices; shared Rust comparison and stable ID ties
```

The batch sort parses each facts object once and retains exact `u64` values in
Rust throughout comparison. It accepts at most 4096 rows, 2 MiB of input and
8192-byte nonempty IDs; malformed or oversized inputs return a JSON error.
Supernova uses this batch operation, compiles release-language/codec patterns
once per invocation, and reuses candidate facts across discovery waves until
title/file proof, peer count, source evidence or selected-file probe inputs
change. New file identities cannot inherit the previous file's probe facts.
Unknown values remain last
in either direction. An absent context leaves
standalone/older-host configuration behavior unchanged. Supernova applies these
checks before its bounded inspection pool and final result cap; VP9 and Other
codec evidence remain known so exclusions cannot silently become unknown.
Normalized provider rows may include typed `streamFacts`; the registry validates
bounded language identifiers and resolution, then forwards the object unchanged
as `behaviorHints.streamFacts`. Supernova uses the same object for upstream
comparison and app sorting, preserving explicit unknowns without reparsing
display text. Cached availability is the verified TorBox state, with no invented
peer count; discovery leaves availability and unproved episode bytes unknown.
`capabilities.configurableCapabilities` opts an installed source into the local
configuration sheet. It must implement `manifest` with the unfiltered source
manifest and `config: { streams, metadata }`, and gate exposed actions using
that config. The bridge also gates protocol requests before HTTP and injects
config into every JS action; internal matching calls remain available.

### Rust metadata services called from JS

Grant `permissions.addonMetadata: true` to use the following capability. JS
supplies normalized source information; Rust handles matching, enrichment,
network budgets, caching, and ambiguity. Scripts do not receive account tokens
or configured addon URLs; provenance uses opaque addon IDs.

```js
const native = { media, episodes };
if (nova.metadata.available()) {
  nova.metadata.checkpoint(JSON.stringify(native));
  const enriched = JSON.parse(nova.metadata.enrich(JSON.stringify({
    details: native,
    sourceSequences,
    query: familyTitle,
    targets: ["imdb", "tmdb:tv", "mal:anime", "anilist:anime"],
  })));
  if (!enriched.error) {
    return { ...native, media: enriched.details.media, enrichment: enriched };
  }
}
return native;
```

`SourceSequence` contains `mediaId`, title/aliases/year, optional season/part and
`declaredCount`, and available episodes `{ id, number, title, released }`.
Episode IDs are stable native IDs including the provider prefix. Include the
opened entry even if it is absent from search results. AniKoto retains site
parsing and related-entry discovery in JS and reuses the already-fetched rows.

`EnrichmentResult` contains `status` (`confirmed`, `ambiguous`, or `missing`),
`inventoryRevision`, `details`, show `connections`, and `episodeMetadata` keyed by native episode ID.
A connection records an opaque `addonId`, `mediaId`, typed IDs, and confirmation
basis. Conflicting identifiers remain typed claims with a conflicting basis;
they do not create outbound stream aliases. `details.episodes` retains native
playback numbering. The generic protocol adapter applies confirmed display
metadata and aliases separately without replacing stable IDs.

For the other direction, plugins call:

```js
const match = JSON.parse(nova.metadata.resolveEpisode(JSON.stringify({
  target: request.lookup,
  sourceSequences,
})));
if (match.status !== "confirmed") return [];
// Refresh tokens using match.sourceEpisodeId, not a canonical playback ID.
```

The result includes `sourceEpisodeId`, `sourceMediaId`, and native `number`.
The same Rust engine supports separate seasons, split/merged cours, unequal
part lengths, continuous numbering, ongoing declared counts, and unique title
anchors. Explicit season/cour labels before a subtitle (for example,
`Show Season 2: A New Arc`) retain their season identity while searching the
parent series name. The later entry may start after the parent series; it must
still pass episode alignment and identifier/conflict checks. Unlabeled titles
keep the strict year check. Local mapping cache keys include the matcher version
so parser improvements replace obsolete results. A standalone later-season
entry may number its own episodes as season 1; its explicit title label supplies
alignment context only when complete regular counts prove a single season and
absolute numbering starts at episode 1. Native IDs and metadata numbering stay
unchanged, and only available source episodes map. It rejects missing parts, numbering gaps, duplicate editions,
conflicting years/titles, specials, and ambiguous mappings. Shortened series
names need two globally unique positional episode anchors with equal season
counts and no conflicting anchors to confirm the remaining positions.

### Installed addons as the enrichment network

Rust resolves explicit external IDs first, then searches remaining enabled,
available addon catalogs declaring search support and fetches candidate details
through ordinary catalog/meta endpoints. Already connected addons skip redundant
title searches. Confirmed
identifiers can find further compatible metadata addons, connecting IMDb,
TMDB, MAL, and AniList when the installed sources provide those IDs. `targets`
expresses the desired connection namespaces; it does not synthesize IDs or
promise that an installed addon provides every namespace. Cinemeta is an
ordinary installed source, with no hidden fallback when disabled or removed.

The app publishes an immutable addon snapshot on inventory changes. Enrichment
runs on fetch workers with a five-second deadline, up to 32 requests, 100
previews per search response, six detail candidates, and 2 MiB responses.
Visited requests and a nested-operation guard prevent lookup cycles; nested
JS providers receive a deadline bounded by the remaining metadata budget.
Optional failures preserve native metadata and playback. `checkpoint` saves a
bounded native details response before optional JS discovery so a subsequent
timeout can return that response without resuming interrupted JS. It is available
only during a details operation and validates provider ownership.

Host metadata caching allows 256 KiB entries under the same 2 MiB session
storage cap used by JS; JS storage keeps its 16 KiB entry cap. Successful results
last 30 days and persist across restarts through the app-injected
`MetadataCache` backend (128 entries, 8 MiB total, 256 KiB each). Failed refreshes
retain confirmed mappings for unchanged inputs; explicit conflicts invalidate
them. Missing/ambiguous results stay session-only for 30 seconds. Cache keys include
source sequence/availability, requested namespaces, and the addon inventory
revision. Manifest objects are canonicalized so identical inventories keep
their revision across restarts. Oversized results remain usable without caching.
Field-selection implementation versions also participate in the fingerprint.
Empty strings do not block fallback. Display fields are selected after conflict
filtering, and another accepted provider may fill missing episode art/text.
Duplicate episode aliases retain per-addon provenance until that filtering,
then collapse to one outbound alias. Native IDs and availability stay intact.
Official Cinemeta candidates also receive bounded live-endpoint thumbnail
repair before mapping, using the remaining enrichment deadline. It requires
one-to-one normalized-title matches within the same IMDb series and matching
special/regular classification, preserving native episode identities. Unique
titles tolerate missing/differing dates; repeated titles require a unique air-date
match within one calendar day, including month/year boundaries. The
matcher version is part of cache keys so matching fixes invalidate obsolete results.

Ordinary addon details also use this service. Bundled and standalone entries
retain native availability. Main series may add confirmed regular episode
coverage from another enabled addon identifying the same IMDb/TMDB TV parent.
`metadata/coverage.rs` uses ID/alias/alignment evidence to reconcile partial
seasons and alternative numbering without duplicate cards. Existing saved
episode IDs and numbering are retained when sources change or return shorter
lists; refreshed source IDs become owned stream aliases. The app reuses its
existing episode cache as the baseline for Detail, Home and prefetch. Confirmed episode metadata supplies meaningful titles, dates,
artwork, descriptions, and canonical season/episode numbers. Aliases are stored
as `novaStreamIds` with `novaConnections` and `novaMetadataRevision`; typed show
claims use `novaExternalIds`. The inventory revision prevents obsolete cached
aliases from routing after addons change. Source ownership restricts private
IDs to their owner; foreign requests use confirmed aliases accepted by the
recipient manifest. Non-global aliases additionally require matching provenance.
Library history, downloads, and sync continue using original native IDs.
Fresh aliases refresh cached pickers and restart an open stream search; search
generations reject stale replies, while active playback is left alone.

Settings → Addons searches installed names, descriptions and URLs and filters
All / Catalogs / Metadata / Streams / Subtitles. Disabled addons remain visible
there. Contextual providers show “Streams for other sources.” Additional sources
are installed by URL; this version does not integrate an external directory.

## Injected JavaScript API

| API | Result |
| --- | --- |
| `nova.http.get(url, JSON.stringify(headers))` | JSON string with `status`, `url`, `contentType`, `body`, or `error` |
| `nova.html.select(html, cssSelector, JSON.stringify(fields))` | JSON string of row objects |
| `nova.storage.get(key)` | Stored string, or an empty string |
| `nova.storage.set(key, value)` | Empty string on success, error string on failure |
| `nova.log(message)` | Bounded diagnostic log |
| `nova.metadata.checkpoint(JSON.stringify(details))` | Empty string on success, error string otherwise; native fallback for details operations |
| `nova.metadata.available()` | Whether addon metadata is available outside a nested lookup |
| `nova.metadata.enrich(JSON.stringify(request))` | JSON string with normalized details, connections, and episode metadata, or `error` |
| `nova.metadata.resolveEpisode(JSON.stringify(request))` | JSON string with confirmed native episode identity or missing/ambiguous status |
| `nova.crypto.base64UrlEncode(value)` / `base64UrlDecode(value)` | UTF-8 opaque ID encoding |
| `nova.crypto.rc4Base64Url(value, key)` | Padded URL-safe RC4 output for the site's VRF convention |
| `nova.crypto.aes256CbcDecrypt(ciphertextBase64, keyBase64, ivBase64)` | UTF-8 plaintext with PKCS#7 padding removed, or an empty string on invalid input |
| `nova.crypto.hmacSha256Base64Url(value, key)` | Unpadded URL-safe HMAC-SHA256 signature |

CSS fields have `{ selector, value }`. An empty selector means the row itself;
`value` is `text`, `texts` (joined descendant text), `html`, or an attribute name.
Field lookups may visit at most 2,000,000 nodes per call (native work is outside
the script budget); a call that exceeds it returns `[]`.

## Runtime limits

Each operation gets a fresh QuickJS heap (32 MiB, 512 KiB stack), a script
budget excluding blocking HTTP time, and a whole-operation deadline
(AniKoto: 30 seconds). The optional manifest limit `scriptTimeMs` defaults to
5,000 ms and is capped at 10,000 ms; Supernova requests 10,000 ms for matching,
metadata processing and configurable sorting, while AniKoto retains the default.
Increasing this limit does not extend the whole-operation deadline. HTTP is HTTPS GET on port 443 to declared domains only.
Every redirect and DNS result is checked; private/reserved addresses, URL
credentials, and system proxy routing are denied. Response bodies and final
JSON output are capped at 2 MiB. AniKoto permits 32 requests, including
redirects, and 5 redirects per request. HTML inputs, selection rows, headers,
storage entries/writes, and logs have additional bounds. Storage is namespaced
and limited to the running session. The JS context has no filesystem, process,
socket API, native module loader, or unrestricted `fetch`.

## Playback and downloads

The provider resolves direct MP4/HLS links, MegaPlay's encrypted source API
(AES-256-CBC plus short-lived HMAC tokens), and Mewcdn playlist fragments and
host mappings. MegaPlay's `s=tcdn` image-wrapped segment variant is omitted:
standard mpv cannot demux its image prefix. Vidstream's normal HLS servers are
supported. Other embedded players remain unsupported.
`Referer`/`Origin` and other permitted request headers and external subtitle
files reach in-app mpv and survive resume prompts and Android decoder reloads.
English subtitles are ordered first when supplied by MegaPlay. Headers are
also persisted with MP4 download jobs.
Finite HLS episodes can also be downloaded through `nova-download`: the highest-bandwidth variant and its audio/subtitle groups, initialization maps, byte ranges and ordinary AES-128 keys are saved as a local playlist bundle. Provider headers accompany playlist, segment and key requests. Completed segments survive pause/resume; partial segments restart. Removing the episode download removes its entire bundle, including keys, subtitles and partial files. Automatic watched cleanup waits until the active HLS episode closes so the ending remains playable. Live playlists, DASH and unsupported encryption remain unavailable for offline download.

Deferred streams also support Download: each attempt resolves a fresh link. Download-job credentials, selection tokens and playback URLs remain process-only; the separate Supernova result cache can retain validated non-secret resolver tokens. Signed HTTP transfers restart partial files on retry and never write URL/validator sidecars. Unfinished jobs after restart require selecting Download again; completed media remains offline. Private HLS download is unavailable because its playlist bundle would retain signed URLs. Ordinary direct MP4/HLS and P2P downloads keep their existing resume behavior.

## Checks

```sh
cargo test -p nova-providers -p nova-download -p addons
cargo check --workspace --locked
```

Provider regressions use HTML/JSON fixtures, including VRF padding, real page
sizes, stable episode IDs across token refreshes, encrypted embeds and signed
tokens, subtitles, failed-server isolation, foreign library IDs, separate
seasons, split/merged episode sequences, reverse canonical stream aliases,
later seasons crowded out by side stories, configured AIOStreams/Torrentio
request routing, stale replies after alias refresh,
continuous episode numbering, metadata ambiguity, and sandbox
limits. Download tests use local HTTP servers. These checks do not
establish availability of the live site or individual video hosts.

## Tracker identity evidence

`ExternalIds` retains typed MAL/AniList anime and manga, IMDb, and TMDB movie/TV
claims alongside legacy fields. Stremio normalization accepts explicit prefixes,
official catalog URLs and known field aliases, retains conflicting claims, and
never interprets an undeclared bare number as an anime tracker ID. Addons keep
their original source and episode IDs. Tracking uses anime namespaces only;
confirmed canonical episode labels/aliases are context, not writable coverage.

The app retains typed identity evidence from preview/detail metadata for tracking.
It resolves the selected tracker directly or via AniList's official MAL
cross-reference, then offers bounded alias search and explicit manual alignment.
IMDb/TMDB sources remain supported by this manual path; no curated mapping dataset
is bundled. See [anime tracking behavior](../../docs/tracking-behavior.md).

## Installed ZIP addons

Production JavaScript sources are maintained in the separate `nova-addons`
repository under `addons/<id>`. This crate embeds source snapshots exclusively
under `cfg(test)` in `test-fixtures/addons`; production has no source fallback
and no build-time JavaScript concatenation.

`AddonPackage::parse` loads one addon from a ZIP, optionally inside one enclosing
directory. Required files are `manifest.json`, `stremio-manifest.json`, `LICENSE`
and `NOTICE.md`. An absent `scripts` declaration defaults to `[entry]`; an
explicit list is nonempty, unique and ordered, with `entry` last exactly once. Scripts are
UTF-8 `.js` files, joined with `\n;\n`. `assets` explicitly lists local resources.
Every archived file must be declared or be one of the four required documents.
IDs use lowercase ASCII letters, digits, `_` and `-`; semantic versions and the
Stremio `nova.<id>` identity/version must match. Archives are limited to 8 MiB,
16 MiB expanded, 256 entries and 2 MiB assembled JavaScript. Unsafe paths,
duplicate entries, symlinks, encrypted entries and missing files are rejected.
The parser validates configuration defaults/collections and compiles the exact
global JavaScript syntax in a bounded QuickJS context without executing addon
code, installing host APIs or reading user preferences.

The app supplies immutable snapshots with `set_installed_packages`; ongoing
workers retain their package `Arc`. `mark_known_provider_ids` preserves removed
or unavailable private namespaces. Assets resolve through `provider_asset_bytes`
only from an installed package's declaration. Compatibility-named
`fetch_builtin_addon*` functions now dispatch installed packages.

Build distributable ZIPs with `scripts/package-addon.py --source-root PATH
--all` (or one positional addon ID). The source root is explicit; only manifest
inputs and license/notices are included. The tool uses sorted entries, stored
compression, fixed timestamps and permissions, emits a SHA-256 file, and verifies
every output with this crate's `validate-package` example before publishing it.
Pass `--validator PATH` to reuse a prebuilt validator. Build outputs, fixtures,
credentials and undeclared files never enter the archive.

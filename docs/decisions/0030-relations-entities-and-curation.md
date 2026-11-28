# 0030 – Relations: entities, evidence and curation

Date: 2026-11-11 · Status: accepted · replaces the view "Relations (light)" · extends: 0013
(performance), 0022 (triage, activity log), 0012 (`record_key`)

## Context

The previous view only showed which identifiers wrote to each other in the chats: at most 150
circles, without calls, email, contacts, device and places, with no way to the records behind a
connection, and recomputed on every request.

Scope (2026-11-11): "graph + details/evidence" and "curation". Out of scope:
manual entry of entities and connections, AI suggestions, saved diagrams, events/POIs,
organisations, artifact nodes from the viewer.

## Decision

The view is an **analysis**, not a new data source: every connection leads to the records it was
derived from, and everything not stated that way in the source (persons, places, device users) is
drawn dashed and marked as "derived".

### Structure

```
Records of the selection (global filters) ──▶ Facts: two endpoints, kind, direction, time, one piece of evidence
                                                │   once per selection, stays in memory
     Level, time range, curation (sidecar) ─────┤
                                                ▼
              Assembly: persons (union-find), places (grid cells), folding, focus
                                                ▼
          Excerpt: focus · most important · neighbours · path · common · search · evidence
```

`crates/flown6-query/src/relations.rs` (server; reading and caches in `flown6-view`) and `web/src/relations.ts` (HTML export) perform the
same computation; `web/scripts/compare.mjs` compares the answers of both, `npm run check` tests the
export against the same expectations as the Rust tests. Orderings everywhere follow the identifiers
(code points), never the order of the rows.

### Identifiers

| Key | Meaning |
| --- | --- |
| `tel:+999…` | phone number, international (from `+…`, `00…`, messenger identifier `…@s.whatsapp.net`) |
| `tel:0999…` | phone number as in the source – **country codes are not guessed** |
| `mail:a@example.org` | email, lower case |
| `name:<package>:<name>` | only a name or an account identifier; valid only within this app |
| `@self[:<source>]` | the device user (outgoing, "Ich", "Me" …), per source of a merged case |

Group and channel identifiers are not persons. The spellings of the source are preserved.

### Facts

| Kind | Endpoints | Origin |
| --- | --- | --- |
| Message | sender → recipient, otherwise sender → other participants of the conversation; an incoming message (description with a direction) makes the device user a participant, so in a one-to-one conversation it goes to the device user and in a group to all members including the device user; without a conversation value it goes to the device user | descriptions with `views.chat` |
| Call | device user ↔ remote party, directed when the direction is known | category `calls`: first populated field of `number`, `phone`, `phone_number`, `address`, `e164_number`, `raw_number`, `original_number`, `formatted_number`, `remote_user`, `partner_jid`, `target`, `contact`, `party_name`, `contact_name`, `target_name`; direction from `outgoing`, `direction`, `call_type` |
| Email | sender → each recipient | category `email`: `from_address`, `sender_address`, `from`, `sender` → `to`, `recipient_address`, `recipient`, `receiver`, `cc`, `bcc` (lists, also JSON); without both, `views.chat` counts |
| Contact | contact entry ↔ phone number/email | category `contacts`: `phone`, `phone_number`, `number`, `phones`, `canonized_phone`, `e164_number`, `email`, `emails`, `jid`, `whatsapp_id`, `identifier`, `addresses`; name from `display_name`, `name`, `real_name`, `nickname`, otherwise first and last name; `is_me`/`is_owner` = own identifier of the device user |
| Place | device ↔ grid cell (0.002°, about 200 m) | derived table `locations` (schema ≥ 5) |

The field names are a fixed list taken from the catalog's descriptions; a description without these
fields contributes nothing. The global filters (search, time, tags, lists, sources, scope) apply to
communication and places. Contacts say who an identifier belongs to and therefore only follow the
filters on origin (sources, deleted, duplicates).

### Assembly

- **Persons** via union-find over contact entries and device users with their identifiers. An
  identifier in several contacts **of the same device** with **different** names (a family's
  landline) does not connect; the same name twice does. ID: `person:nutzer[:<source>]`, otherwise
  `person:<smallest identifier>`; an ID with curation is kept.
- **Places**: the strongest grid cell becomes a place; each further cell joins a place in one of its
  eight neighbouring cells (leader algorithm with integers, so that server and export compute the
  same).
- **Device**: per source of a merged case, otherwise the case; **device user** as a person,
  connected to the device by a derived edge without evidence.
- **Levels**: "Persons" folds the identifiers of a person into it; "Identifiers individually" shows
  person —uses→ identifier —communicates→ identifier.
- **Focus** (start view, never the whole graph): devices, device users, pinned entities and the
  endpoints of connections with tagged or commented evidence, plus for each entity the six strongest
  neighbours (at most three places), at most 80 nodes. Each node states the number of its further
  connections; everything is reachable via double click, search, "Find path" (breadth-first search
  up to depth 6) and "Common".

### Curation

Only in the viewer (applied and read-only in the HTML export), in the sidecar `case.notes.db`:
`relation_entities` (label, note, `pin`/`exclude`), `relation_merges` (identifier or person →
person; empty target = detached from its person), `relation_hidden_links` (hidden connection). Every
change has its inverse and is recorded in the activity log (`relation.label`, `.note`, `.pin`,
`.unpin`, `.exclude`, `.include`, `.merge`, `.detach`, `.unmerge`, `.hide`, `.unhide`). Source data
is never changed or deleted. A connection hidden on one level is also missing from the folded part
of the other level; excluded entities are missing from every view.

### Interface

| Call | Content |
| --- | --- |
| `GET /api/relations?<filter>` | focus (level persons) |
| `POST /api/relations` | `{query, mode, level, from, to, ids, have, limit, offset, q}` → `{level, nodes, edges, entities, connections, messages, more, found}`; `edges` are all connections among the delivered entities and those already shown (`have`). Read-only; POST because identifiers can contain arbitrary characters |
| `POST /api/relations/evidence` | `{query, level, from, to, ids: [a, b], kind, limit, offset}` → evidence (newest first, the same record once) with kind, direction and `data`, count per kind, conversations |
| `GET`/`POST /api/relations/curation` | read the curation or apply a change (`op`: `entity`, `merge`, `detach`, `unmerge`, `hide`, `unhide`) |

### Performance (ADR 0013)

The facts of a selection are created in one pass over the affected records and stay in memory (the
last three selections; about 40 bytes per fact). The graph per level, time range and sidecar state
also stays in memory (the last eight); time range, level and curation need no new pass. The browser
only receives excerpts: at most 200 entities per response ("Most important"), 500 neighbours, 200
pieces of evidence per page; the diagram holds at most 600 entities and says so when it is full.

### User interface

Toolbar (view, level, from/to, layout, size, search, types, find path, common, hide, fit, reset,
export as CSV), canvas with icons per type, edges with count and direction (thickness = volume),
legend. On the right the application's viewer: "Details" (entity or connection, curation) and
"Evidence"; a piece of evidence opens in the specialised viewer, "Open in data" jumps to the data
view. The canvas is a custom SVG renderer with a deterministic force layout and the colors of the
design tokens.

## Rejected

- **Embedding a graph library:** installable and freely licensed, but several hundred kilobytes more
  in every HTML export, a separate color system next to the design tokens and a layout with a random
  component. With at most 600 nodes the custom renderer is enough.
- **Assuming a country code** ("079 …" as `+41…`): remains a guess; the investigator joins such
  numbers via "Merge".
- **Sender of outgoing messages as the device user's own identifier:** quite a few descriptions put
  the remote party in the sender field; the rule would attribute foreign identifiers to the user.
- **Stored overall graph in the case file:** would depend on filters and curation; the case file
  stays unchanged.
- **Grouping places by distances:** trigonometric functions are not guaranteed to round identically
  in server and browser; the neighbourhood of grid cells is exact.

## Consequences

- `GET /api/relations` returns a different shape than before (`nodes[].id` instead of `key`, edges
  with `kinds`).
- New tables in the sidecar; older sidecars receive them on opening. `notes.json` of the HTML export
  carries `relations`.
- Tests: unit tests of the derivation (Rust and export with the same expectations), HTTP tests with
  an invented case (`tests/relations.rs`, `examples/relations-demo.rs`), comparison server ↔ export.
- Open: account identifiers as a separate type (today "name per app"); own identifiers of the device
  user from account and device information; address-book edge device ↔ contact; rewrite curation
  when merging cases (`flown6 merge` changes `@self`/`geraet` into `…:<source>`); export as GraphML;
  tested only with invented data, not with a large real case.

## Addendum 2026-11-26: English API values

The enum-like values of the relations API were German and are English now: edge kinds `message`,
`call`, `email`, `place`, `uses`, `owns` (were `nachricht`, `anruf`, `email`, `ort`, `nutzt`,
`besitzt`); entity types `person`, `identifier`, `device`, `place` (were `person`, `kennung`,
`geraet`, `ort`); person subtypes `user`, `contact`, `manual`; focus reasons `device`, `user`,
`pinned`, `marked`; level `person` | `identifier`. The level `kennung` is still accepted on requests
(server and export). Nothing of this is stored: the results live only in memory caches, and the
viewer does not persist the level. The entity **IDs** keep their prefixes (`geraet`, `person:nutzer`,
`ort:<cell>`, `kontakt:…`), because curation in existing cases (`relation_entities`, merges,
hidden links) refers to them; they are opaque identifiers, not display text.

## Addendum 2026-11-27: places only from device positions, warm-up (geo-rel G2, G11)

- **Places:** the device ↔ place facts come only from map descriptions with
  `views.map.subject: device` (ADR 0078, level 5). Locations someone shared in a chat, a
  searched or saved place are no visits of the device and no longer link it to a place.
- **Warm-up:** the facts of a selection take seconds to build on a large case the first time.
  Hovering or focusing the Relations entry (rail, command palette) asks
  `POST /api/relations/warm {query}` (read-only, `202`), which builds them in the background for
  the current filters; one warm-up at a time, a request arriving meanwhile waits for it and
  then reads from the cache. After opening, cases with at most 2 million chat records (counters
  per description) warm up once the first requests are through (`wait_quiet`); larger cases only
  on the hover. Applying merges/hidden to the cached preparation incrementally remains open.

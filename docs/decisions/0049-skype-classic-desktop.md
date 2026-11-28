# 0049 – Skype (classic) on the desktop

Date: 2026-11-12 · Status: accepted · extends: 0048

## Context

Skype Classic profiles (`main.db` with messages, contacts and account) occur on Windows systems,
but FLOW had **not a single** messenger description for Windows; Skype existed only for Android
and iOS. Skype Classic (up to version 7.x) was common on Windows computers until about 2018 and stores chats, calls and file transfers
locally in an SQLite database `AppData/Roaming/Skype/<account>/main.db`.

## Decision

Five descriptions `windows/com.skype.skype/{messages, contacts, calls, file_transfers, account}`
(`kind: sqlite`, no engine code):

- **messages**: messages with conversation (Conversations), author and display name, time, edit time,
  text (`body_xml`, XML entities decoded) and type (text, contact request, call start/end,
  file transfer, media …). The direction follows from the author: messages of the local account
  (`Accounts.skypename`) are outgoing. Chat view as with the mobile messengers.
- **contacts**: contacts with name, location, phone numbers, e-mail, profile text, "last online".
- **calls**: per call and participant (Calls + CallMembers) start, duration, direction, conference.
- **file_transfers**: sent/received files with partner, times, path, size, result.
- **account**: the local account (Skype name, name, e-mail …) – owner of the conversations.

Fixture from `tools/fixtures/make_skype_fixtures.py` (synthetic, real column names). Values that
border on an e-mail address in the SQLite record end or start with brackets, otherwise the
PII guard takes the contiguous bytes for a real address.

## Consequences

- Skype Classic chats appear under "Messages" with history, contacts and calls in their
  categories.
- The new Skype (from version 8, Electron, data in IndexedDB/LevelDB) is not covered, nor is
  Skype on macOS/Linux (same `main.db`, different path – same template).

## Checked

- All five descriptions pass `flowN6 validate`.
- A real `main.db`: messages with correct direction, types (contact request, text)
  and decoded texts; contacts and account.

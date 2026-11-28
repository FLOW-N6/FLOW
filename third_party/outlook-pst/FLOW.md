# FLOW's copy of outlook-pst

Source: `outlook-pst-ost` 1.3.0 from crates.io (Microsoft's `outlook-pst` 1.2.0 with the fixes
listed in `VENDORED.md`), MIT, see `LICENSE`. Used read-only by `crates/flown6-mail` (ADR 0085).

Why a copy: neither published crate reads every real PST. `outlook-pst` 1.2.0 fails on stale heap
counters and on messages without a sub-node tree, `outlook-pst-ost` adds those fixes and the
Outlook 2013+ OST layout but cannot read a single embedded message (forwarded as attachment).
`pstsmith` 0.1.0 (MIT) reads embedded messages but not the OST layout. This copy is
`outlook-pst-ost` plus the reader fixes below, ported from pstsmith 0.1.0
(Copyright (c) 2026 The pstsmith contributors, MIT). Each is marked `FLOW` in the source.

1. `src/ltp/prop_type.rs`: `PtypObject` (0x000D) is a known property type. Without it the property
   context of every embedded message and OLE attachment failed (`Invalid PC BTH Record wPropType`).
2. `src/ltp/tree.rs`: every record of a BTH leaf is read and an unreadable one is an error. Before,
   reading stopped silently at the first unreadable record, so all properties after it were lost.
3. `src/messaging/attachment.rs`: the embedded message is looked up in the sub-node tree of the
   attachment node (MS-PST 2.4.6.2.2), not in that of the parent message, and read after the file
   lock is released (`read_embedded` takes the lock again; it is not reentrant).
4. `src/ltp/prop_context.rs`: a heap-stored property with HNID 0 is an empty string/binary of its
   type (Outlook writes present empty strings so), not `PtypNull`.
5. `src/messaging/message.rs`: an unreadable property, sub-node tree, recipient table or attachment
   table no longer fails the whole message. The rest of the message is returned and the reasons are
   in `Message::read_errors()` (FLOW's own addition, not from pstsmith). Before, a message whose
   attachment table had a damaged block was lost with its subject, times and body.

Not taken from pstsmith: its multi-valued GUID reading (`outlook-pst-ost` reads them
concatenated, checked against real OSTs) and everything about writing.

When a published crate carries all of these, `flown6-mail` goes back to it and this copy is removed.

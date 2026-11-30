# Collate changes to DesignCraft

The [upstream revision marker](../../tools/fork/upstream-revision) records the latest reviewed DesignCraft commit.

The import through `ecce20f17241e78e4cb915b235506d33d7d62f0a` includes DesignCraft’s editor, document-format, rendering and browser changes since `b7a8a9ac`. Collate retains its own desktop identity, profiles, update channel and packaging. DesignCraft’s nightly launcher, signing workflows, keys, and nightly artwork are excluded from the snapshot.

Croatian hyphenation remains deferred. The pattern file offers LPPL or an older Unicode-style data licence. Both fall outside the current Craft licence allowlist. Revisit the import when Craft approves one of those terms or an allowlisted pattern set becomes available. [DesignCraft PR #2425](https://github.com/storytold/designcraft/pull/2425) · [Craft licence policy](https://github.com/storytold/craft-contrib/blob/main/standards/licences.md)

| Path | Change | Upstream potential |
| --- | --- | --- |
| `.github/workflows/ci.yml` | Fork-owned pinned CI with the upstream workspace gate and unsigned macOS build. | Fork configuration. |
| Other upstream workflows | Removed mutable reusable workflows for upstream distribution, reporting and platform jobs. Their versions remain available in upstream Git history. | Fork configuration. |
| `.github/CODEOWNERS`, `tools/fork/` | Security-sensitive review paths and local sync fixtures. | Fork configuration. |
| `xtask/src/layers.rs`, `Cargo.toml`, `Cargo.lock` | Register the native transport and typed adapter, and resolve the fork's updater dependencies. Drop unused manifest entries for the upstream updater and the absent `crates/testkit` path that stopped Dependabot. | Fork configuration. |
| `crates/engine/src/lib.rs`, `tooling.rs`, `recovery.rs`, `cmd/file/save.rs`, `tests/file_guard.rs` | Narrow deferred-document edit hooks and recovery limits for a room-bound document. The file access guard registers the app-owned encrypted journal. | Generic integration point after review. |
| `crates/engine/src/cmd/file/place.rs`, `crates/ui-egui/src/app/files.rs` | Shared File > Place and drop reuse the native artwork importer and PDF options, then defer the embedded graphic until confirmation. | Fork integration. |
| `crates/doc/src/edit.rs`, `crates/engine/src/cmd/object.rs`, `crates/engine/src/cmd/text/caret.rs`, `crates/engine/src/deferred_edits.rs`, `crates/ui-egui/src/canvas/input.rs` | Reuse native text-frame conversion in a deferred edit, route early typing to the confirmed frame, and keep Page tool selection local to each peer. | The shared conversion helper could be upstreamed. |
| `crates/ui-egui/src/app*`, `canvas.rs`, `chrome/status_bar.rs`, `lib.rs` | Launch the collaboration window, service peer events on the app thread, draw presence overlays and preserve the ordinary close transaction. | Fork integration. |
| `crates/doc/src/modular_grid.rs`, `crates/engine/src/cmd/modular_grid.rs`, `crates/ui-egui/src/modular_grid.rs` | Modular baseline grid calculation, page and parent guides, and dockable preview. | Collate page-layout feature. |
| `crates/ui-egui/src/paragraph_rag.rs`, Paragraph panel and style dialogs, `crates/doc/src/attrs/`, `crates/compose/` | Dockable Rag Options and its paragraph style section. The six native rag patterns have a fork-owned composition module and regression suite. Paragraph language preserves character-level language overrides. | Collate typesetting feature. |
| `crates/engine/src/cmd/text/statistics.rs`, `crates/ui-egui/src/panels/properties/info.rs`, `chrome/control_bar.rs` | Selection text counts in Info and both typography control groups at wide window sizes. | Fork integration. |
| `apps/collate-room-server/`, `packaging/room-server/`, `crates/ui-egui/src/collaboration/server.rs` | Unattended native room hosting, revision persistence, invitation rotation and service installation. Desktop and server share the document and peer protocol. | Fork configuration. |
| `crates/collab-core/`, `crates/designcraft-collab/`, `crates/ui-egui/src/collaboration/`, `chrome/status_bar.rs` | Stream large embedded artwork with bounded staging and recovery, and show local missing fonts while editing. | Collate collaboration. |
| `crates/ui-egui/src/updates_ui.rs` | Replace the built-in release source with an injected native updater action. | Generic injection point after review. |
| `crates/ui-egui/src/theme.rs` | Use the bundled Inter face as a fallback for keyboard shortcut glyphs. | Generic macOS display fix. |
| `apps/designcraft/`, `crates/ui-egui/src/about.rs`, `chrome/`, `menus/` | Collate identity, separate profiles, sparkle startup and removal of restricted upstream product marks. | Fork integration. |
| `apps/collate-hub/`, `crates/collab-core/src/native/hub.rs`, `crates/ui-egui/src/collaboration/team.rs`, `dock.rs`, `chrome/start_screen.rs` | Experimental hub: email sign-in, teams, always-on team documents, and the Share panel in the dock. | Collate collaboration. |

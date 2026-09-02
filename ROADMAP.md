# wasabi roadmap

wasabi is being built in public toward a dependable Linux-first replacement for browser-based WhatsApp use. A destination ships only when its data, mutations, loading, empty, offline, permission, and failure states are operational.

## Core foundation

| Status | Work |
| --- | --- |
| Done | Native GPUI shell, icon-only rail, responsive chat/list/drawer layout, light/dark/system themes, bundled Inter typography, reusable tokens, and honest states. |
| Done | Hydrate-first startup, durable SQLite projections, cancellation-aware background work, scoped invalidations, and deterministic shutdown. |
| In progress | Split the remaining root responsibilities into focused entities and reducers for routing, overlays, pairing, notifications, and transfers. |
| Planned | Central command registry generating bindings, tooltips, menus, and Keyboard Shortcuts from one source. |
| Planned | Accessibility pass for focus order, screen readers, contrast, reduced motion, and high text scaling. |

## Pairing, session, and recovery

| Status | Work |
| --- | --- |
| Done | QR pairing, phone-number codes, expiry/cancel/retry behavior, cached startup, reconnect state, and explicit logout. |
| Done | Specific forced-logout, client-outdated, rate-limit, and temporary-ban recovery surfaces. |
| Planned | History-sync recovery surfaces, linked-device management, relink diagnostics, corrupt-settings recovery UX, and resumable initial history progress. |

## Chats, search, and timeline

| Status | Work |
| --- | --- |
| Done | Active/archived pagination, filters, pin/mute/archive/read actions, drafts/favorites, FTS search, anchored navigation, and measured rows. |
| Done | Viewport-preserving prepends, non-jumping incoming messages, reply navigation, reactions, edits, starring, deletes, revoke, and clear. |
| Done | Browse durable starred messages from the chat list header, open them in context, and unstar them in place. |
| Done | Render received location and contact cards in the timeline, quotes, chat-list previews, and notifications; share cached contacts and manually entered static locations. Live-location tracking stays planned. |
| Done | Paint downloaded sticker stills in the timeline. Animated stickers play unless Reduce motion is on. |
| Done | Render received poll and quiz cards from stored proto fields and submit encrypted single- or multi-option votes. Poll creation stays planned. |
| Done | Render received template, buttons, list, and native-flow cards plus their replies. URL/call/copy and button/list/native quick replies complete. Events and group invites render as cards. |
| In progress | Complete content projection/rendering for video notes, system, and remaining unsupported messages. |
| Done | Forward eligible messages to cached conversations from the message action sheet. |
| Done | Receipt and reaction detail overlays from stored per-user rows. |
| Done | Record, send, and play voice notes (16 kHz mono Opus in Ogg) from the composer and timeline. |
| Done | In-chat next/previous search, typing transmission, and expiring presence. |
| Planned | Grouped global search. |

## Contacts and groups

| Status | Work |
| --- | --- |
| Done | Cached New Chat address book, verified unknown-number lookup, real group creation, distinct direct details with live/durable About metadata refresh, profile photos in the conversation header, information drawer, and chat list (disk-cached only), real group participants/admin roles, and offline snapshots. |
| Done | Real group creation, subject/description editing, add-member search, admin promotion/demotion, participant removal, permission controls, leave confirmation, truthful disconnected snapshots, and join-request review. |
| Done | Block, unblock, and delete-contact from direct details. Block state is live-only; delete contact removes the saved name without deleting the chat. Report is omitted because the protocol requires a message id. |
| Done | Get and reset a group invite link from details when the linked account is an admin. The URL is fetched live, copied to the clipboard, and revoked through a cancel-first confirmation. |
| Planned | Join via invite link, QR of the link, sharing into chats, and deeper role explanations. |

## Composer and media

| Status | Work |
| --- | --- |
| Done | Multiline text, per-chat drafts, reply/edit context, Enter-to-send, durable staging, multi-kind outbox, progress/cancel/retry, and verified cache. |
| Done | Local categorized Unicode emoji picker that inserts at the composer caret. |
| Done | Save As and Reveal in Files for media already in the local cache. |
| Done | Lightbox for downloaded photos, stickers, and video stills; videos open in the system player. |
| Done | Send a downloaded image to the current chat as a sticker. |
| Done | Device-local auto-download policy for photos, audio, video, and documents with conservative size caps. |
| Done | Voice recording from the composer, durable staging/send, and timeline playback of cached audio. |
| In progress | Live-account interoperability for each media class, metadata fidelity, and visible thumbnail loading. |
| Done | Group mention suggestions, cached-contact sharing, manual static-location sharing, and poll voting. |
| Planned | Poll/event creation and live-location sharing/tracking. |

## Settings and Linux integration

| Status | Work |
| --- | --- |
| Done | Two-pane Settings shell, appearance/text/composer preferences, notification controls, cache usage/quota/path/clear, XDG autostart, and logout. |
| Done | Account profile editing, live privacy categories with supported values, blocklist unblock, outgoing link-preview sync, device-local auto-download, honest shortcuts, and Help license/path/log copy. |
| Planned | Disappearing defaults, wallpaper, spellcheck, archive/history management, and remaining diagnostics. |
| Planned | Tested Wayland support and common Linux packages; Windows and macOS follow Linux core GA. |
| Planned | Tray behavior only after it is reliable across supported desktops. |

## Reliability, performance, and releases

| Status | Work |
| --- | --- |
| Done | Separate headless/desktop suites, migrations, settings tests, synchronized release metadata checks, changelog, SemVer beta convention, reproducible benchmark, redacted logging policy, checksummed Linux tarball workflow, and public beta/support documentation. |
| Done | Fixture-backed history-sync, reconnect, outbox, transfer, lifecycle, and descriptor recovery; startup stale-pending reconciliation cursor-pages every chat. |
| In progress | Recorded dedicated-account and cross-client media certification using the public reliability matrix. |
| Planned | 20,000-chat/100,000-message dataset, 60 fps scroll gate, latency budgets, repeated soak tests, AppImage/Flatpak, reproducible artifacts, and update channel. |
| Planned | Security audit and privacy review before stable 1.0. |

## Core GA gates

| Status | Acceptance gate |
| --- | --- |
| Planned | Pairing and returning-session recovery pass on fresh and large accounts. |
| Planned | Text and every advertised media send survive brief disconnects with correct retry classification. |
| Planned | Direct and group details never invent identity or permission data. |
| Planned | Every advertised setting persists across restart and performs its real action. |
| Planned | Search, anchoring, notifications, destructive actions, and rapid chat switching pass race tests. |
| Planned | Supported sizes, themes, and 100/125/150% text scales have no clipping or overlaps. |
| Planned | Performance, lifecycle, descriptor, cache, and plaintext-log gates pass on the Linux reference machine. |

## Post-core parity modules

These rail destinations remain hidden until each module passes its functional and visual gate.

| Status | Module | Scope |
| --- | --- | --- |
| Planned | Calls | History/favorites, incoming calls, direct/group voice and video, device selection, screen sharing, links, and waiting rooms. |
| Planned | Status | List/viewer, muted updates, text/image/video publishing, deletion, and privacy controls. |
| Planned | Channels | Discovery/following, update feed, media, reactions, information, mute/unfollow/report. |
| Planned | Communities | Announcements, subgroups, membership, joining, creation, group linking/unlinking, and management. |

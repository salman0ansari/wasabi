# What works today

This page describes the shipped behavior in wasabi `0.4.0-beta.1`. It is a capability inventory, not a promise about unfinished controls. Features without a complete data source, failure state, and usable workflow stay hidden.

## Account and startup

| Status | Capability |
| --- | --- |
| Done | Link an account using a rotating QR code or a short-lived phone-number code. |
| Done | Reopen cached chats immediately while reconnecting in the background. |
| Done | Stream and commit history-sync chunks behind a single-account gate; malformed, oversized, and cancelled fixture cases are covered without logging content. |
| Done | Show pairing expiry, reconnect, and storage failures as specific in-product states. |
| Done | Surface forced logout, unlink, outdated-client, rate-limit, and temporary-ban states with specific recovery copy while keeping cached chats. |
| Done | Log out through a confirmation that distinguishes unlinking from local-data removal. |
| Done | Persist device settings independently from the linked account. |
| Done | Enable standards-based XDG autostart. |
| Done | Edit the linked profile name, About, and photo while connected. Empty names are rejected; photo removal confirms first. |

## Chats and search

| Status | Capability |
| --- | --- |
| Done | Browse cursor-paginated active chats with All, Unread, device-local Favorites, and Groups filters plus Archived. |
| Done | Show a disk-cached contact or group photo on chat list rows and search hits when one is already stored; otherwise keep initials. |
| Done | Preserve protocol ordering: pinned chats first, followed by recent activity. |
| Done | Search loaded chats and the complete local message FTS index, then open the exact message in context. |
| Done | Search inside the selected conversation with Ctrl/Cmd-F, move through matches, and open each result in context. |
| Done | Browse starred messages from the chat list header, open one in context, and unstar it from the viewer. |
| Done | Search the cached address book, page through deterministic name ordering, and open existing contacts offline. |
| Done | Verify an international number with the linked account before starting an unknown-number chat. |
| Done | Create a real group from cached contacts with an acknowledged identity and duplicate-safe uncertain-delivery handling. |
| Done | Pin, mute, archive, and mark chats read or unread through synchronized controls. |
| Done | Clear or delete a chat through distinct, cancel-first confirmations naming the exact conversation. |

## Messages and composer

| Status | Capability |
| --- | --- |
| Done | Read cursor-paginated history and send text, image, video, audio, document, and voice-note messages with supported captions. |
| Done | Record a voice note from the composer when the draft is empty, send it as 16 kHz mono Opus in Ogg, and play cached voice notes and other audio from the timeline. |
| Done | Measure multiline and multilingual bubbles from rendered layout so resizing and text scaling do not overlap. |
| Done | Preserve the visible history anchor across prepends and incoming messages, with an explicit jump-to-newest control. |
| Done | Keep independent, restart-safe drafts for each chat. |
| Done | Grow the composer to six visible lines; `Enter` follows the preference and `Shift+Enter` inserts a newline. |
| Done | Insert Unicode emoji from a local categorized composer picker at the caret; Escape, click-outside, or the toggle closes it. |
| Done | Mention cached group participants from `@` suggestions and send their identities in protocol mention context. |
| Done | Bind sends and actions to the immutable chat identity captured at submission time. |
| Done | Keep failed outgoing rows visible and retry them under the same message identity. |
| Done | Reconcile stale pending sends across the complete cursor-paginated chat set after reconnect, including accounts larger than 500 chats. |
| Done | Restore composer text when a send fails before durable acceptance. |
| Done | Reply to text or media, persist reply context, render quotes, and navigate to the original message. |
| Done | Edit acknowledged outgoing text inside the protocol window with optimistic rollback. |
| Done | Copy, star, react to, delete locally, or revoke eligible sent messages through real protocol actions. |
| Done | Forward eligible text and media to cached conversations from the message action sheet. View-once, unavailable, revoked, and system rows stay ineligible. Closing the picker sends nothing. |
| Done | Render reaction aggregates with counts and the linked account's own selection. |
| Done | Open a reaction list from a chip showing each person who reacted, resolved from the contact cache. |
| Done | Open receipt details from outgoing delivery ticks, grouped as Delivered and Read from stored per-user rows. Incoming messages never expose a read-by list. |
| Done | Render received location and contact cards. Share a cached contact card or a manually entered static location; live-location tracking and sharing remain unavailable. |
| Done | Render received poll and quiz cards and submit single- or multi-option encrypted votes. Poll creation and result aggregation are not exposed. |
| Done | Render received template, buttons, list, and native-flow cards. URL, call, copy, quick-reply, and list-selection actions work; replies, events, and group invites render as cards instead of “Unsupported message”. |

## Media

| Status | Capability |
| --- | --- |
| Done | Stage outgoing files durably, recover interrupted attachments after restart, and cancel safely. |
| Done | Stream encryption and upload without buffering an entire file in memory. |
| Done | Download received media into a bounded, content-addressed, SHA-256-verified cache. |
| Done | Paint a still-image thumbnail for downloaded photos and stickers in the timeline. Animated stickers play from the verified cache unless Reduce motion is on; decode failures keep the still frame and label. Downloaded voice notes and other audio show a play control; video and documents keep their existing cards. |
| Done | Open a downloaded photo, sticker, or video in a lightbox. Navigation stays inside the current cached timeline window. Videos are opened with the system player rather than a fake in-app decoder. |
| Done | Save a cached download to a chosen path and reveal it in the file manager. A missing cache file drops back to download instead of claiming the file is still present. |
| Done | Convert a downloaded image into a WebP sticker (max 512×512) and send it to the current chat through the durable outbox while connected. |
| Done | Configure the download location and actively enforced cache quota. |
| Done | Inspect cache usage and clear downloaded media through an explicit confirmation flow. |
| Done | Auto-download newly received photos, audio, video, or documents when the matching device-local setting is on, the session is connected, the payload is remote, and the known size is under 16 MB (64 MB for video). |

## Contacts and groups

| Status | Capability |
| --- | --- |
| Done | Open direct-contact information on demand; direct conversations never display Participants. |
| Done | Block or unblock a direct contact when the live block state is known, and delete a saved contact name for a bare phone-number identity without deleting the chat. |
| Done | List cached groups in common on direct details when a stored group snapshot includes that contact; tapping opens the group. |
| Done | Refresh a direct contact's real About metadata when connected and retain the last authoritative value for honest offline viewing. |
| Done | Render a contact or group profile photo in the conversation header and information drawer when the linked account provides one, keeping initials when the photo is unavailable or restricted. |
| Done | Load real group subject, description, participant count, identities, and admin roles. |
| Done | Retain the last server-backed group snapshot for honest disconnected viewing. |
| Done | Edit group identity and permissions; add, promote, demote, or remove real participants; and leave through acknowledged, exact-target workflows. |
| Done | Review pending group join requests while connected, then approve or decline one person at a time through cancel-first confirmations. |
| Done | Get or reset a group invite link from details when you are a group admin. The URL is fetched live while connected, copied to the clipboard, and revoked through a cancel-first confirmation that names the group. |
| Done | Render unavailable or privacy-restricted data as unavailable instead of fabricating rows. |

## Desktop integration and settings

| Status | Capability |
| --- | --- |
| Done | Use a native, icon-only rail with accessible labels and hover tooltips. |
| Done | Keep the information drawer closed until explicitly opened; use an overlay and scrim at compact widths. |
| Done | Use light, dark, or Linux system appearance. |
| Done | Configure text size, Enter-to-send, notifications, download location, and media-cache quota with persistence. |
| Done | Load and change supported privacy categories from the linked account, list the blocklist, and write the outgoing link-preview preference so it syncs to linked devices. Offline privacy rows show the last snapshot or stay unavailable. |
| Done | Receive Linux notifications respecting mute, focus, sound, and preview privacy. |
| Done | Focus the exact conversation when a notification is activated. |
| Done | Show only working keyboard shortcuts and honest Help metadata (version, MIT license, settings path, data directory, redacted logs). |

## Intentionally not exposed yet

Calls, Status, Channels, and Communities remain hidden until their end-to-end workflows are ready. Remaining core-GA work is tracked in the [roadmap](../ROADMAP.md).

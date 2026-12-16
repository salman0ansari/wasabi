# Wasabi Studio WhatsApp companion (opt-in)

A separate Linux process for the pinned public whatsapp-rust SDK. The
[normal Linux bundle](../../docs/RELEASING.md) builds this independent Cargo
workspace, installs its executable beside Wasabi, and binds the packaged app
to that exact companion image. Ordinary startup does not start the worker.

From an owned Studio Workspace, open **Link** and choose QR linking,
**Link with phone number…**, or **Reconnect saved link**. Phone-number
linking reviews your own international account number before requesting one
SDK-generated code. On your own phone, open **WhatsApp → Linked Devices →
Link a Device → Link with phone number instead** and enter the displayed
code there. Don’t share the code. It expires, and Wasabi never requests a
replacement automatically or sends a push prompt.

Studio passes the held protocol-directory capability and a private bounded
pipe to the worker. The reviewed number and short-lived pairing code aren’t
saved in Studio’s chat database or written to logs. QR payloads are painted
as private bitmaps, not stored or copied. A successful link is saved in the
isolated protocol store. **Stop locally** ends the process; manage provider
authorization via Linked Devices on your phone. Stopping does not unlink.

Opening a saved WhatsApp chat shows its linked controls, not the local
outbox composer. When disconnected or connected to a different account, the
connection control opens **Link** without starting a connection. Keyboard
selection can focus **Write WhatsApp text…** or the connection control;
activating Write opens the editor, not a send.

In the Workspace Inbox, **WhatsApp only** shows saved linked chats, with
**All**, **Direct**, and **Groups** views. Search looks only at messages
already saved in that view. Filtering, searching, and opening a result do
not request history, mark a chat read, or send a read receipt. The broader
Inbox, local Archive, Favourites, and Starred are separate views.

The Workspace reopens its last explicitly selected linked conversation if the
same saved route is still available. This does not connect, change unread or
resume an action. In the linked composer, **Save draft locally** keeps text
and any exact saved reply for that chat in this Workspace. The draft opens
when you choose to compose with the matching authenticated link. A missing
or changed quote must be removed explicitly before sending plain text.
Admitting a confirmed send removes that draft as part of recording the
attempt; an unknown result never comes back as an unsent draft.

Live sends require explicit action. Plain text to an exact saved standalone
group requires a separate review and
confirmation. The worker checks current membership and posting settings for
that group inside the action. It does not send to announcement groups,
communities, or groups with disappearing messages enabled. It reports the handoff or an unknown outcome. If a short-lived exact
message ACK has server time and no rejection attributes, it can additionally
show “Acknowledged by WhatsApp.” This does not establish any group member’s
delivery or read state. The SDK’s
normal same-ID repair only covers previously unaddressed devices of originally
included group members; Studio never resends the command. It does not send its
local outbox or request chat history. Scope-checked passive observations are distinct from
local-only chat settings. No optimistic linked status is inferred from a local
command. Supported attachment download requires a separate review; it does not
automatically fetch or open anything.

Wasabi is unofficial. Connecting unofficial software may put an account at
risk. This reconstructed source has not been tested against WhatsApp.

For confirmed direct text sent by Studio, the message menu can separately
review Edit or Delete for everyone. Editing is limited to unquoted text
within 15 minutes and deletion to within 48 hours; WhatsApp may reject a
request sooner. Older messages without an exact protected sender ID aren't
eligible. A local request never updates the saved message optimistically. A
matching authenticated update changes the visible text/search or stores a
terminal tombstone. A missing result is not replayed.

For a new own text with an exact saved group reference and matching server
ACK, **Delete for everyone on WhatsApp…** can review and confirm a sender
revoke within 48 hours. The worker checks current membership of the same
ordinary group; it cannot revoke another member’s message. Only a matching
authenticated self revoke changes the saved message or search. The app never
replays the request. Group Edit stays unavailable: the pin’s ordinary edit
resolves current PN/LID rather than accepting the original group author
namespace. Older group messages have no newly attested operation authority.

In a saved WhatsApp direct chat, open the WhatsApp text composer and
choose **Create poll…**. Review bounded text options and single or multiple
answers separately from **Confirm send on WhatsApp**. This uses the SDK's
regular poll creation, not local fixture ballots. The app reports handoff,
not delivery, and does not create an optimistic sent card. It won’t resubmit
an identical poll in the same saved direct chat from this link, even when
the handoff response is missing.

In an ordinary saved linked group, choose **Create group poll…** in the
chat controls. Review the destination, question, options and selection
limit, then separately confirm. The companion checks fresh membership,
ordinary posting and disappearing-message settings, and that the SDK’s
routing snapshot agrees with the verified roster. It declines if that
scope can’t be verified. Wasabi reports handoff or uncertainty, never a
delivery receipt or vote tally, and won’t resubmit the same question and
choices for that group even if their order changes. This doesn’t touch the
text draft or create a local sent card.

Incoming regular WhatsApp text polls open as read-only cards in linked
direct and group chats. The card shows the saved question, options, and
selection limit, not vote counts or a ballot. Only bounded plain poll
creations are saved; protected, expiring, quiz, or mutable-option variants
aren’t retained. A matching authenticated sender revoke hides the card.
The separate Workspace-local fixture polls are unchanged. If this connection
received and saved an eligible ordinary poll, **Vote on WhatsApp…** lets you
review your selections, then separately confirm. Group voting also checks
the original creator, current membership, posting settings and exact group
routing before a single SDK handoff. Wasabi doesn’t collect vote totals,
mark your vote accepted, or repeat a vote with an uncertain outcome.

**WhatsApp message info…** on an acknowledged own group message shows a
local snapshot of distinct observed delivery and read receipt senders from
this link session. It uses one identity namespace from the send's existing
roster preflight, and only receipts observed after the matching ACK. Counts
are separate, not a roster or a claim about everyone. Missing receipts and
older, evicted or stored-only messages remain unconfirmed. No member identity
is shown or persisted, and opening Message Info makes no network request.

In a saved linked group, **WhatsApp group info…** opens a review. Only
**Load group info** requests current metadata. This view requires exact current
membership and shows when it was fetched. The roster is limited to 64 rows and
not saved. Member names appear only when matched to this workspace’s existing
linked contact records; no bare addresses, numbers, or automatic contact lookups
are shown or performed.

From a fully loaded group snapshot, current admins can separately review and
confirm a description change or removal. The worker checks current membership
and authority, then passes WhatsApp the previous description token from the
exact reviewed version. A conflict is not applied or rebased; a missing result
is not replayed. The preview stays unchanged until the user loads fresh group
info. Group names and membership are not changed by this action.

For an exact saved incoming direct text, the message menu offers **Send
WhatsApp read receipt…** and a separate confirmation. The normal SDK uses
the account’s saved read-receipt privacy (the sender may be told, or only the
account’s other devices). This is not Studio’s local Mark read or the linked
chat-level setting. Opening and scrolling never request a read receipt.
Necessary transport and delivery acknowledgements still occur separately.
Wasabi does not retry or treat a handoff as receipt delivery.

**Unlink this device…** is separate from Stop locally. It only appears for
the exact current authenticated companion and has a separate confirmation.
The SDK’s server confirmation is the only successful unlink result; timeout,
disconnect and local shutdown do not confirm removal. Uncertain requests
are not retried. No saved chats, drafts or local protocol files are deleted.
Use WhatsApp → Linked Devices on your phone to check an uncertain result.

A confirmed unlink is also recorded in its exact held protocol store. After
confirmation, **Review a fresh link…** can preserve that old store under a new
local name and make room for a fresh one. This review does not start the
worker; choosing QR or phone-number linking is a separate action. A suspended or uncertain
unlink never enables store rotation or reuse. Old linked chats stay saved
locally and aren’t automatically attached to the fresh identity.

**WhatsApp connection → My WhatsApp display name…** reads only a name
observed on this exact linked connection through the SDK's own-account
app-state event. It does not read the device label, other people's push names,
or request a name refresh from WhatsApp. An explicit reviewed replacement
uses the SDK's name-only app-state operation without advertising presence.
A request result alone does not update the displayed name. Without a later
matching observation, the result stays unconfirmed and a private, name-free
hold prevents Wasabi from repeating the change from that store. Check the
name in WhatsApp on your phone if unconfirmed.

With an authenticated link, **WhatsApp connection → My WhatsApp About…**
lets you review a replacement (no expiration) or separately confirm clearing
your own About through the SDK's modern profile call. Wasabi doesn’t read the
current About or save the proposed text to local storage. A confirmed response
is shown only when the service acknowledged the change. A missing result
isn’t replayed, even after restarting the companion.

In **New WhatsApp chat**, **Privacy…** appears on an exact saved contact.
Choose Block or Unblock and confirm separately. The companion uses only the
contact's proven local PN/LID mapping and sends one normal SDK privacy
request. That action doesn't query the blocklist or infer current status
from an acknowledged request. An uncertain request is not repeated. This
does not remove local chats, messages or drafts.

Separately, **WhatsApp connection → Blocked contacts… → Check on WhatsApp**
requests a fresh snapshot for the connected account. The private view shows
only names already saved in the current Workspace when identities match
exactly. Unmatched entries have no displayed identifier. The result expires,
is never saved or refreshed automatically by Wasabi, and cannot be used
to block or unblock anyone.

**New WhatsApp chat → Find by phone number…** can explicitly check one
international number with the connected account. Only an exact registered
direct result from the pinned SDK can be opened, and that takes a separate
**Open chat** action. No contacts are imported or messages sent; a new local
conversation retains a protected route and only the phone’s last four digits
as its label, not a readable full address.

In an ordinary saved direct chat, **Share static location…** accepts two
manual decimal coordinates. Review the exact chat and point before
confirming. The standard SDK sends a single fixed point, without using
device location, maps, or an upload. A handoff is not delivery. Wasabi
doesn't add a provisional message, save the coordinates in its Workspace
history, or repeat an ambiguously handed-off pin.

On an intact saved incoming message with ordinary link-preview text,
**Link preview details…** shows the host and bounded text supplied with the
message. The site isn’t fetched, opened, or verified. No preview URL, path,
thumbnail, or tracking data is saved by this feature, and the literal
message text is unchanged. An observed edit, revoke or removal hides the
original preview. Wasabi doesn’t reconstruct previews for older messages.

In a saved linked chat, **Shared media & files…** lists attachment details
already saved in that chat without downloading or opening anything. Choose
**Photos & videos** (JPEG, PNG, MP4), **Audio** (Opus clips and voice notes),
or **Documents** (PDF). **All** also includes static stickers. **Load older**
continues through saved history in the selected category. **Jump to original**
opens the exact message and nearby saved context, even offline. **Back to shared
media & files** returns to the same category and page.
Neither action downloads the attachment or changes read state or drafts.
For an eligible attachment, **Check save availability…** checks the matching
connection’s temporary capability; only then can you separately confirm
**Download and save copy**. Copies are bounded to 8 MiB and never overwrite
an existing file. Older attachments may appear without a way to download
them. Wasabi doesn’t decode, preview, or play audio, and view-once and
disappearing attachments are excluded.

A currently enrolled standalone group with exact verified details can be left
through **WhatsApp group info → Leave group on WhatsApp…**, then a separate
confirmation. Wasabi rechecks membership and records an at-most-once intent
before calling the normal SDK verb. A successful request acknowledgement is not
proof of removal; only a matching authenticated self-removal notification is
reported as observed. The group’s local history and drafts remain untouched.
Wasabi will not repeat an admitted leave for that saved group in the same
protocol store; check WhatsApp if the outcome is uncertain.

**New WhatsApp chat → New WhatsApp group…** reviews an ordinary group name
and one to eight exact, individually selected saved contacts before sending
one create request. Wasabi opens only the group returned by WhatsApp; it
doesn’t assume that every contact joined or send fallback invitations. An
uncertain request isn’t repeated for that same title and member set.

Current admins can use **WhatsApp group info → Load group info → Remove member…**
next to a saved regular member, then review the group and the contact’s masked
phone ending before separately confirming. This requires a fresh, unambiguous,
versioned standalone roster of at most 64 members. Wasabi rechecks the roster
and role before one SDK call, and reports only the exact typed response. The
same protocol store won’t repeat an attempted removal for that group and saved
contact. The roster is not changed optimistically and local messages and drafts
are left intact.


**WhatsApp group info → Add member…** picks one already-saved contact and
requires a separate confirmation. It requires an exact current admin and a
roster whose saved phone identities can be compared without any discovery.
Wasabi reports an exact accepted, refused, or invitation-required reply. It
never sends that invitation, fills in missing identities, changes the local
roster optimistically, or repeats an admitted add for the same group/contact
in that protocol store.


For newly saved received group text with an exact protected reference,
the message menu can review a **Reply on WhatsApp**. The same-group reply uses
the saved original text and the authenticated author and stanza ID, not
embedded quoted content or display labels. The exact group and current
membership are rechecked at confirmation. Older group rows without a
reference, edited or revoked text, media, or an unresolved author don’t
produce a quoted send. An uncertain submission is never repeated by Wasabi.


On a saved received direct text, **React on WhatsApp… → Remove my reaction**
appears only after Wasabi observes a supported active reaction from the
linked account. Review that reaction and confirm separately. Wasabi rechecks
the same saved message and observed reaction before handing off one normal
removal. It doesn’t remove someone else’s reaction or change the visible
count until a matching WhatsApp event arrives. A request won’t be repeated
for the same observed reaction, even after reconnecting.

In a group, **React on WhatsApp…** separately confirms an emoji or removal on
intact received text with an exact protected author and message ID.
Wasabi checks current ordinary-group membership and uses the normal typed
reaction call. No source message body is sent as part of the reaction. If
the outcome is uncertain, the saved target stays blocked even after this
protocol store reconnects. The result reports handoff only; reaction counts
change only on matching authenticated events, including exact own group
echoes when they are received.


**Pin or unpin on WhatsApp…** reviews one intact saved received message in
its own direct or ordinary group chat. Choose 24 hours, 7 days, 30 days,
or Unpin, then confirm separately. The normal SDK action requests a change
for everyone in that chat; it does not copy the message body or change
Wasabi’s local pins. An uncertain handoff remains blocked across restarts.
Wasabi reports the typed handoff only and does not present an active pin
or assume anyone else’s pinned list changed.

The message menu’s **WhatsApp reaction details…** is a read-only view on an
eligible saved received text. It uses only supported locally observed
reactions. **You** is matched to the link’s authenticated own actor. Contact
names require an exact already-saved directory match; otherwise reactions
are anonymous. No roster fetch, read receipt, or reaction change is sent.

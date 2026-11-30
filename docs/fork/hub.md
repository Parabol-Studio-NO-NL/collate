# Run a Collate hub

A hub is one always-on program for a studio. People sign in to it by email, it keeps their teams, and it hosts every team document so the document is there whenever someone opens Collate. Nobody passes invitations around: a person opens a document from their Home screen and is in it.

This is experimental. Editors and hubs from this branch only work with each other.

## What runs where

| Piece | Where | What it holds |
| --- | --- | --- |
| `collate-hub` | A Mac mini, an office machine or a small Linux VPS | Accounts, teams, each team document with its artwork and confirmed edits |
| Collate | Each designer's Mac | A key that identifies that computer to the hub, and whatever documents are open |
| A mail service | Yours | It delivers sign-in codes and "you were invited" notes |

Editors talk to the hub over Collate's encrypted peer transport (iroh, QUIC over UDP). There is no web server, certificate or database to run. One hub process serves the control channel on one UDP port and starts a room for each document that someone has open. A room with nobody in it goes back to sleep after 15 minutes; its edits are already on disk.

## Try it on one Mac

```sh
cargo build --locked --release -p collate-hub -p designcraft
hub="$HOME/Collate Hub"
./target/release/collate-hub serve "$hub" &
export COLLATE_HUB="$(cat "$hub/address.txt")"
DESIGNCRAFT_CONFIG_DIR="$(mktemp -d)" ./target/release/designcraft --sample &
DESIGNCRAFT_CONFIG_DIR="$(mktemp -d)" ./target/release/designcraft &
```

Without `--mail-command` the hub writes each message to a file in `outbox/` inside its data directory and logs the file's name. Read the sign-in code from there.

1. In the first window, open **Share**, enter a name and an email address, choose **Email me a sign-in code** and enter the code.
2. Name a team and choose **Create team**. Invite the second address under **Members**.
3. Choose **Add this document to …**. The document moves to the hub and reopens from it.
4. Under **Who can open this document**, choose **Invite** beside the second person.
5. In the second window, sign in with the second address on the Home screen. The document is under **Team documents**. Select it.

## Put it on a studio machine

Give editors the text in `address.txt`. A person pastes it into **Server address** the first time they sign in, and Collate remembers it. For a managed install, set `COLLATE_HUB` in the environment instead.

```sh
collate-hub serve DATA_DIR [--relay] [--port UDP_PORT] [--invite-only] [--mail-command COMMAND]
```

- **A VPS with a public address.** Allow the hub's UDP port (7340 unless `--port` says otherwise) in its firewall. Each open document's room listens on a UDP port the system picks, so either allow outbound-initiated UDP broadly or add `--relay` so editors that cannot reach a room directly go through the encrypted iroh relays.
- **A Mac mini or office machine behind a router.** Add `--relay`. Editors find the hub through the public iroh relays and connect directly where the network allows. No port forwarding is needed. Keep the machine awake.
- `--invite-only` lets only invited addresses sign in once the first account exists.

The address names the hub's key, which is in `hub.key`. Keep the data directory and the address stays valid across restarts and moves.

## Mail

`--mail-command` is a shell command the hub runs for each message. The recipient is in `COLLATE_MAIL_TO`, the subject in `COLLATE_MAIL_SUBJECT`, and the text arrives on standard input. Addresses are limited to letters, digits and `._%+-` before the `@`, so they are safe to pass on. Two examples:

```sh
# A local mail transfer agent
collate-hub serve DATA_DIR --mail-command 'mail -s "$COLLATE_MAIL_SUBJECT" "$COLLATE_MAIL_TO"'

# A script of your own that calls your mail provider
collate-hub serve DATA_DIR --mail-command /usr/local/bin/collate-send-mail
```

A sign-in code has six digits, works for ten minutes, allows five tries, and only signs in the computer that asked for it.

## What is on disk

| Path | Contents |
| --- | --- |
| `hub.json` | Accounts, signed-in computers, teams and the list of documents |
| `hub.key` | The hub's private key |
| `address.txt` | The address to give to editors |
| `rooms/ID/` | One document: its starting state, artwork and confirmed edits, in the [room server's format](room-server.md) |
| `removed/` | Documents taken off a team, kept until you delete them |
| `outbox/` | Messages, when no mail command is set |

The directory is private to the user that runs the hub and is stored in plaintext. Back up the whole directory with the hub stopped or from a filesystem snapshot. To get one document out as a file:

```sh
collate-hub export DATA_DIR DOCUMENT_ID NEW-FILE.designcraft
```

## Who can do what

- Anyone who can reach the hub can ask for a sign-in code, unless `--invite-only` is set. Signing in shows a person only the teams their address is in.
- Any team member can add a document and invite an address to the team. The person who added a document, and the team's owners, choose which members can open it.
- A team owner can remove a member. Removing someone, or taking a document away from them, closes that document's room and changes its access, so a way in handed out earlier stops working. People in the room at that moment are disconnected and reopen it from Home.
- Everyone who can open a document can edit it. There is no view-only access yet.

## Limits today

- A room holds three editors at once, as in a [room server](room-server.md).
- An editor has one shared document open at a time. Opening another team document leaves the first.
- A document with linked artwork has to have it embedded before it is added to a team.
- The hub reads a whole document into memory to add it, and keeps each open room's artwork in memory.
- A computer's key for the hub is a private file beside Collate's preferences. It is not in the Keychain yet.

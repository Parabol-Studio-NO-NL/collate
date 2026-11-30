# Run a Collate hub

A hub is one always-on program for a studio. People sign in to it with their email address, it keeps their teams, and it hosts every team document so the document is there whenever someone opens Collate. Nobody passes invitations around: a person opens a document from their Home screen and is in it.

This is experimental. Editors and hubs from this branch only work with each other.

## What runs where

| Piece | Where | What it holds |
| --- | --- | --- |
| `collate-hub` | A Mac mini, an office machine or a small Linux VPS | Accounts, teams, each team document with its artwork and confirmed edits |
| Collate | Each designer's Mac | A key that identifies that computer to the hub, and whatever documents are open |
| A mail service (optional) | Yours | It delivers sign-in codes and "you were invited" notes. Without one, teammates hand each other codes |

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

Without `--mail-command` the hub sends no mail. While no one has signed in, it prints a setup code in its log for the first person.

1. In the first window, open **Share & Comments**, enter a name and an email address, choose **Enter a code from a teammate** and enter the setup code.
2. Name a team and choose **Create team**. Invite the second address under **Members**. The panel shows a one-time code for them.
3. Choose **Add this document to …**. The document moves to the hub and reopens from it.
4. Under **Who can open this document**, choose **Invite** beside the second person.
5. In the second window, sign in on the Home screen with the second address and that code. The document is under **Team documents**. Select it.

## Put it on a studio machine

Give editors the text in `address.txt`. A person pastes it into **Server address** the first time they sign in, and Collate remembers it. For a managed install, set `COLLATE_HUB` in the environment instead.

```sh
collate-hub serve DATA_DIR [--relay] [--port UDP_PORT] [--invite-only] [--mail-command COMMAND]
```

- **A VPS with a public address.** Allow the hub's UDP port (7340 unless `--port` says otherwise) in its firewall. Each open document's room listens on a UDP port the system picks, so either allow outbound-initiated UDP broadly or add `--relay` so editors that cannot reach a room directly go through the encrypted iroh relays.
- **A Mac mini or office machine behind a router.** Add `--relay`. Editors find the hub through the public iroh relays and connect directly where the network allows. No port forwarding is needed. Keep the machine awake.
- `--invite-only` lets only invited addresses sign in once the first account exists.

The address names the hub's key, which is in `hub.key`. Keep the data directory and the address stays valid across restarts and moves.

## Signing in

A person signs in with their email address and a one-time code. The code comes one of two ways:

- **From a teammate.** Under **Members**, **Code** beside someone who has not signed in yet makes a code for them. Anyone in the team can do this. Send it in any chat. It works once, for that address, within 7 days. A team owner can also make one for a member who has signed in before, and anyone can make one for themselves under **Code for another computer**. A hub without mail invites people this way, and the inviter sees the code straight away.
- **By mail**, when the hub has a mail command: six digits that work for ten minutes, only on the computer that asked.

The hub keeps handed-over codes only as SHA-256 digests. Five wrong guesses throw a code away.

## Mail

Mail is optional. It saves a step for people who sign in on a new computer without a teammate at hand. `--mail-command` is a shell command the hub runs for each message. The recipient is in `COLLATE_MAIL_TO`, the subject in `COLLATE_MAIL_SUBJECT`, and the text arrives on standard input. Addresses are limited to letters, digits and `._%+-` before the `@`, so they are safe to pass on. Two examples:

```sh
# A local mail transfer agent
collate-hub serve DATA_DIR --mail-command 'mail -s "$COLLATE_MAIL_SUBJECT" "$COLLATE_MAIL_TO"'

# A script of your own that calls your mail provider
collate-hub serve DATA_DIR --mail-command /usr/local/bin/collate-send-mail
```

For a few people, a free plan is plenty:

- **A Google Workspace or Gmail account** with an app password sends through `smtp.gmail.com`, with no domain setup. The account needs 2-Step Verification, and a Workspace admin must allow app passwords. On a Mac, keep the password in the Keychain (`security add-generic-password -s collate-hub-smtp -a ADDRESS -w`) and read it in the script with `security find-generic-password -s collate-hub-smtp -a ADDRESS -w`. A hub with a fixed public address can use Workspace's SMTP relay service instead, allowed by IP address, with no password at all.
- **Resend** (3,000 messages a month, 100 a day) or **Brevo** (300 a day) send from your own domain once you add their DNS records.

A script for any SMTP service, using `curl`:

```sh
#!/bin/sh
# /usr/local/bin/collate-send-mail: sends one message through SMTP.
# Keep SMTP_USER and SMTP_PASSWORD in the hub's service environment, not in this file.
# Names with letters such as æ, ø and å need an encoded subject.
SUBJECT="=?UTF-8?B?$(printf %s "$COLLATE_MAIL_SUBJECT" | base64 | tr -d '\n')?="
{
  printf 'From: Collate <%s>\r\nTo: %s\r\nSubject: %s\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n' \
    "$SMTP_USER" "$COLLATE_MAIL_TO" "$SUBJECT"
  cat
} | curl --silent --show-error --ssl-reqd --url "smtps://smtp.gmail.com:465" \
    --user "$SMTP_USER:$SMTP_PASSWORD" --mail-from "$SMTP_USER" --mail-rcpt "$COLLATE_MAIL_TO" --upload-file -
```

## What is on disk

| Path | Contents |
| --- | --- |
| `hub.json` | Accounts, signed-in computers, teams and the list of documents |
| `hub.key` | The hub's private key |
| `address.txt` | The address to give to editors |
| `rooms/ID/` | One document: its starting state, artwork and confirmed edits, in the [room server's format](room-server.md) |
| `removed/` | Documents taken off a team, kept until you delete them |
| `outbox/` | Messages the hub would have mailed, when no mail command is set |

The directory is private to the user that runs the hub and is stored in plaintext. Back up the whole directory with the hub stopped or from a filesystem snapshot. To get one document out as a file:

```sh
collate-hub export DATA_DIR DOCUMENT_ID NEW-FILE.designcraft
```

## Who can do what

- Anyone who can reach the hub can ask for a mailed sign-in code, unless `--invite-only` is set. Without mail, only people a teammate gave a code can sign in. Signing in shows a person only the teams their address is in.
- Any team member can add a document and invite an address to the team. The person who added a document, and the team's owners, choose which members can open it.
- A team owner can remove a member. Removing someone, or taking a document away from them, closes that document's room and changes its access, so a way in handed out earlier stops working. People in the room at that moment are disconnected and reopen it from Home.
- Everyone who can open a document can edit it. There is no view-only access yet.

## Limits today

- A room holds three editors at once, as in a [room server](room-server.md).
- An editor has one shared document open at a time. Opening another team document leaves the first.
- A document with linked artwork has to have it embedded before it is added to a team.
- The hub reads a whole document into memory to add it, and keeps each open room's artwork in memory.
- A computer's key for the hub is a private file beside Collate's preferences. It is not in the Keychain yet.

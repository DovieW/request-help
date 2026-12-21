# Request Help from Dovie

A native family support app with a private operator inbox. **Pilot software.**
Windows x64 is the first invitation target. Check the [acceptance checklist](docs/acceptance.md)
with a willing tester before sharing it with family. The Windows builds are
unsigned. There is no unattended agent service or automatic unsigned updater.

## One-time help

1. In the private inbox, enter a computer name and choose **Create invitation**.
   If they have your message on a phone, choose **Copy address and code**.
   They type the displayed address ending in `/invite` into the PC's browser
   and enter the eight characters. No account or camera is needed. If they
   can open your message on the PC, **Copy invitation link** skips code entry.
   Share either option privately. Both expire in 30 minutes.
2. They select **Download for Windows** and open **Request-Help.exe**. The
   download is specific to their invitation. A code allows one download.
   If it is interrupted, use the direct link or cancel and issue a new invitation.
   If Windows or a filter blocks the app, stop and contact Dovie.
3. They choose **Start one-time help**. This consumes the invitation and starts
   an attended window of up to 30 minutes. In the inbox, wait for **Ready to
   connect**, then choose **Open remote desktop**. They must also approve the
   MeshCentral screen prompt.
4. To use the separate Files view, choose **Request file access**. Desktop
   control pauses. The person can decline or allow file management and confirm
   the MeshCentral Files prompt. This allows browsing, copying, editing and
   deleting files accessible to that Windows account. Approval lasts at most
   30 minutes and ends with the current grant. You can reconnect the desktop
   once the Files session is connected.
5. They can close the one-time app or select **End remote access**. You can
   also end all access in the inbox. A disconnected viewer leaves the approved
   window open until someone ends it or it expires.

Screen control itself lets the operator interact with programs and files on
the screen. Close private documents first. Separate Files approval governs
MeshCentral's file manager. It cannot restrict what is visible in desktop apps.

## Repeat help

Installation is optional. While the desktop is idle, the person can select
**Install for future requests**. This installs the app in their Windows account,
stores the pairing in the OS credential store and enables a login helper.
The helper can show an incoming request or an acceptance from Dovie. If
Request Help is already open on Windows, it draws attention to the taskbar
button. Only an approved access window starts MeshAgent.

| How a session begins | What the person controls |
| --- | --- |
| They send a note | Dovie accepts or declines. The person can cancel their request up to the moment they start help, including after acceptance. |
| Dovie requests a connection | They can decline or start attended support. Dovie can cancel in the inbox. Requests expire in 30 minutes. |
| They explicitly enable timed access | For 1–720 hours Dovie can reconnect to their desktop without another desktop prompt. File management still requires fresh approval. |

Closing the installed window ends attended help. Timed help continues until
ended or expired while the account is signed in and connected. Use **End
remote access** to stop it early. A restart or lost connection can end it
sooner. Uninstalling removes local pairing and asks the server to revoke
access. Remove the computer from the inbox if the server could not be reached.

## How it fits together

- The public service serves the invitation, personalized download and device API.
  A direct link carries a ticket in its URL fragment. The code goes only in
  a POST body and is exchanged for a different random ticket in the download.
  Starting help with either copy consumes both tickets together. Cancellation
  and expiry apply to both. Keep codes, links and executables private.
  The service stores only hashes of codes, tickets and device tokens.
- The inbox and viewer are separate authenticated HTTPS sites on the private
  network. The viewer opens in a new tab. The server issues a scoped, expiring
  MeshCentral guest share for one device. An existing Access-protected
  MeshCentral deployment can stay independent.
- Each invitation has a dedicated MeshCentral group. On later sessions the app
  uses fresh groups and fresh agent working directories. The broker checks for
  one online node and pins its identity. Maintenance observes real connections,
  retries revocations and retires temporary assets. The original profile-based
  mode remains available for manually staged devices.
- The Windows client checks the service origin, agent hash and settings before
  launch. A Windows job ties the agent to its supervisor. Local stop is checked
  independently of network polling. The unsigned executable's checksum catches
  damaged downloads. It does not authenticate the publisher.

See [service deployment](deploy/README.md), [native builds](desktop/README.md)
and [acceptance and rollback](docs/acceptance.md).

## Local verification

Use Python 3.13 with a virtual environment, stable Rust and the
[native build prerequisites](desktop/README.md).

```sh
python3 -m venv .venv
.venv/bin/python -m pip install -r requirements.txt
.venv/bin/python -m unittest discover -s tests -v
cargo test --locked --manifest-path desktop/Cargo.toml
```

The Python suite uses temporary storage, inert executables and simulated
MeshCentral replies. Rust tests cover the invitation footer, settings, consent
state, request expiry and window lifetime. These checks are safe to run without
a connected family computer.

## Private desktop alerts

On Kubuntu, [the inbox notifier](tools/notify_owner.py) uses a feed-only
credential. It uses the desktop notification service via PyGObject
(`python3-gi`) and opens the private inbox only when you choose **Open support
inbox**. Without PyGObject, it uses a passive `notify-send` alert.
Other clients, including Browser Mods, can poll
`GET /api/notifications?after=0` with a bearer feed token. Persist
`next_cursor` after delivery and continue polling while batches contain 100
events. A feed token cannot log into the inbox or open a viewer.

```json
{"events":[{"id":42,"type":"support.requested","inbox_path":"/inbox"}],"next_cursor":42}
```

Request notes are pruned one day after their expiry. Activity and notification
events expire after seven days. Event payloads omit notes, labels, credentials
and viewer links. Separate MeshCentral logs and private backups have their own
retention policies.

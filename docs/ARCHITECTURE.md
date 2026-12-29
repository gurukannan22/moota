# How Moota is built

Moota copies everything an Android phone will release to a Windows or Mac computer, checks each
copy, names what it could not copy, and can put the backup on another phone.

## Parts

| Part | Job |
| --- | --- |
| `crates/engine` | Talks to phones, copies, checks, restores, reads backups. No interface code |
| `crates/engine` binary `moota-cli` | The same work from a terminal, for testing |
| `crates/fake-phone` | Invented phone for tests and for looking at the screens; never shipped |
| `app/src-tauri` | Tauri commands and events over the engine; one job at a time |
| `app/src` | React screens |

## Engine modules

| Module | Holds |
| --- | --- |
| `adb` | Client for the adb server: devices, shell, receive, send |
| `tools` | Finds adb, or downloads it from Google after the user agrees |
| `names` | Phone paths to names Windows and Mac accept |
| `backup` | Scan, copy, check, catalog, older versions |
| `folder` | Shared backup-folder lock, atomic JSON writes, `Unfinished` parts, and `Older versions` moves |
| `kinds` | Sorts a file into photos, videos, music, documents, chats or other |
| `content` | Runs `content query` and parses its output |
| `personal` | Messages, contacts, call history, calendar: read, save, export |
| `apps` | Lists installed apps, copies installers, names apps whose data is locked |
| `library` | Opens a backup without a phone: list, search, preview |
| `restore` | Puts chosen things on a phone, adding only |
| `whatsapp` | Opens an encrypted chat backup with the user's key and exports it |
| `duplicates` | Finds equal files in a backup and removes chosen copies |
| `iphone` | Opens iPhone backups made by Apple's software |

### adb

adb is not inside the installer, because the
[Android SDK terms](https://developer.android.com/studio/terms) do not allow redistributing the
SDK. `tools` looks for an existing adb first. If there is none, the app asks, then downloads
platform-tools from `https://dl.google.com/android/repository/` into the app's data folder. It
checks the download is a complete zip, unpacks only into that folder (rejecting `..` and absolute
paths), and runs `adb version` before using it.

### Backup folder

```
<folder>/
  moota.json             format version, phone model and serial, times of each backup
  catalog.jsonl          one line per checked file; the last line for a path wins
  last-report.json
  Files/                 ordinary files, in the phone's own folders
  Apps/<package>/        installer files and app.json
  Personal/              messages.jsonl, contacts.jsonl, contacts.vcf, calls.jsonl, calendar.json,
                         calendar.ics, attachments.jsonl, attachments/
  Exports/               readable copies the user asked for
  Older versions/<time>/
  Unfinished/            safe to delete
```

Several phone paths may share one `Files/` local after duplicate copies are removed. The catalog
keeps one checked entry per phone path, and the last entry for a path wins. When removing a copy,
Moota first appends and syncs catalog entries pointing those phone paths at the kept file, then
deletes the removed file. A backup that changes one path with a shared local gives it a new local
name so the other path keeps its checked bytes.

### Messages, contacts, calls and calendar

The phone's shell can read these through `content query`, always with `--user 0` so work-profile
data is not mixed in, so reading needs no app on the phone.
The output quotes nothing: values may hold line breaks, `, date=`, or forged `Row:` lines. First
query `_id` alone and pin later queries to `_id<=M`. Read number columns together and each text
column separately with `_id`, scanning in one pass for exact row starts; any row whose start (or
next row's start) occurs more than once is re-read alone with `--where '_id=<id>'`. Disambiguate
text `"NULL"` from SQL `NULL` with `IS NULL`, then re-check the ids (retrying up to three times if
the list changed). `No result found.` means empty. `Error while accessing provider` means refused:
report it, never treat it as empty.

Picture messages: list `content://mms/part`, read each part with `content read --uri`. Note that
SMS dates are in milliseconds while MMS dates are in seconds (multiplied with overflow checking).
Thread participants come from `content://mms-sms/conversations?simple=true` joined with
`content://mms-sms/canonical-addresses`. `canonical-addresses` ignores projection and always emits
`_id, address`, and `conversations?simple=true` ignores sort and orders rows newest-first (so ids
arrive out of order); both are read with `read_lines`. In a one-to-one received picture message
the sender is that sole participant; in group threads (or when participants are unknown or any
recipient id cannot be resolved) Moota queries `content://mms/<id>/addr` individually because each
shell call is slow. Android shows the shell only received and sent messages: drafts, unsent
messages and picture messages not yet downloaded are hidden and cannot be detected, so the screens
must say they are not included.

Contacts: Android's built-in vCard export swallows errors and can end early while looking complete,
so Moota reads `content://com.android.contacts/{contacts,data,groups}` directly with
`content::read_table` (never requesting `data15`, which prints as `BLOB`) and formats vCard 3.0
itself with proper escaping, UTF-8-safe 75-byte line folding, and per-photo streaming through
`display_photo/<file_id>` with fallback to `data/<data_id>`.

Calls: Moota reads `content://call_log/calls` using only older, widely supported columns so older
phones do not refuse the whole query. Direction, number presentation and video call flags are
recorded as structured JSON; calls with no number are kept, and missing dates are counted in one
problem. Android leaves voicemail entries out of `call_log/calls`.

Calendar: Moota reads `content://com.android.calendar/{calendars,events,reminders,attendees}` and
writes a single RFC 5545 iCalendar (`.ics`) file with shared UTF-8-safe folding and text escaping.
Because Android builds `content://com.android.calendar/attendees` from three joined tables, a plain
`_id` in `--where` is rejected as ambiguous while `Attendees._id` works (`Table.where_id`); sorting
by `_id` and the printed `_id` column stay unchanged. Events with no start time are counted and
left out of the `.ics`; repeating rules and addresses are strictly validated so no value can start
a new property. Time zone blocks (`VTIMEZONE`) are built from bundled IANA zone data via `jiff` so
repeating events keep local clock times across daylight-saving changes on every platform.

Saving `Personal/`: `personal::save` writes every list into `Unfinished/` first and moves it into
`Personal/` only when complete, keeping replaced files in `Older versions/<time>/Personal/`.
Alongside the portable `contacts.vcf` and `calendar.ics`, it writes `contacts.jsonl` and
`calendar.json` (without problems) so later screens can open contacts and calendars without parsing
vCard or iCalendar text. Attachments are named by the SHA-256 of their bytes plus an extension from
a fixed content-type table (else `.bin`), so sender-chosen names or types never enter paths and
identical pictures share one file. Copied attachments are recorded in the append-only
`attachments.jsonl` index so unchanged attachments are not read from the phone again; paths read
back from the index are validated before use and nothing inside `attachments/` is deleted. If the
phone refuses a whole list, that kind is reported as refused and its previous files stay untouched.

### Apps

`apps` lists third-party apps for user 0 with `pm list packages -3 --user 0`, reads installer paths
with `pm path --user 0`, reads optional version metadata with `dumpsys package`, checks sizes and
SHA-256 checksums, and stages files in `Unfinished/`. When `dumpsys package` cannot supply a
`versionCode`, equal file names and sizes are not enough to skip copying: `apps` also asks the
phone for SHA-256 checksums and compares them to `app.json`, fetching again if they differ or
cannot be read. Before placing an updated version, the previous contents of `Apps/<package>/` are
moved away as a whole (`app.json` first, then every other entry directly inside) to
`Older versions/<time>/Apps/<package>/` without overwriting anything already there; the new
installer files are placed next and `app.json` last, so a folder without `app.json` is always
treated as unfinished and fetched again. When two listed package names differ only in letter case,
the first listed is saved and each later one fails with a plain reason without touching any file.
Every listed app is recorded in `AppsReport.locked` because Android keeps private app data locked
away from a computer. Package names stay inside the backup folder (`Apps/` and `last-report.json`);
error sentences, progress updates, and `moota-cli` output never print them.

Inside `backup::run`, `apps: bool` runs after the personal kinds and inside the same backup-folder
lock, filling `Report.apps` as each app finishes so an interruption preserves earlier results.
`save_apps_into` reports `AppsProgress { done, total }` once the list is known (at `done: 0`) and
after each app; `backup::run` sends it on `Progress.apps`, and `moota-cli` prints it as
`Apps: X of Y`. `BackupRecord.problems` counts a refused app list, each app not saved, and each
app-list or path problem line. `moota-cli backup` enables apps by default, accepts `--no-apps`, and
closes with the number of apps whose own data is not included. The desktop app command
(`start_backup`) still passes `apps: false` until the screens are wired for app results.

### Restore

| Kind | How |
| --- | --- |
| Files | Send to the same place. An equal file is skipped. If a different file is there, add ours as `name (from backup)`. Checksum after sending |
| Apps | Install only when missing, all split installers in one session |
| Contacts, calendar | Send the `.vcf` or `.ics`, then open it so the user confirms on the phone |
| Messages, call history | Needs a small phone app that Android will accept as the messages app. Later step; until then the screen says so |
| WhatsApp | Put the encrypted backup and media in WhatsApp's folder before it is set up; the user finishes in WhatsApp. If WhatsApp already has a backup there, stop and say so |

### WhatsApp

The user's 64-digit key opens `msgstore.db.crypt15`. Keep the key in memory only. Write exports as
one HTML file per chat with links to media in the backup, escaping every value from the database.
PDF is made by printing that page. WhatsApp changes its format, so an unknown table or column must
give a clear message, not wrong or missing messages. The format reference is the MIT-licensed
[WhatsApp Chat Exporter](https://github.com/KnugiHK/Whatsapp-Chat-Exporter); keep its notice if
any code is derived from it.

### iPhone

First, open existing backups made by Finder, iTunes or the Apple Devices app, encrypted or not, and
save photos, contacts, messages, calls and notes. Live iPhone backup is a separate step: its library
is young and needs a real iPhone to prove. Do not show it in the app until it has been.

## Between screens and engine

All calls live in `app/src/api.ts`, with types that match the Rust ones. Commands return
`Result<T, AppError>`, where `AppError` is `{ code, message }`: `code` picks the screen,
`message` is ready to show. Error codes: `busy`, `stopped`, `unplugged`, `badInput`, `failed`.

`Destination` is `{ folder, freeBytes, lastBackup }`, where `lastBackup` is the last record in
that folder's `moota.json`, if there is one. The folder picker uses `tauri-plugin-dialog`, called
from Rust only (no dialog permissions are granted to the web page).

| Command | Returns |
| --- | --- |
| `phone_status` | `noTool`, `noPhone`, `unauthorized`, `offline`, `several` or `ready` with the phone |
| `download_tool` | Done, with `tool-progress` events `{ doneBytes, totalBytes }` |
| `scan_phone(serial)` | `{ phone, kinds, files, bytes, refused, skipped }` |
| `start_backup(serial, folder, choices)` | Report plus `folder`; `choices` contains `kinds` and `personal` |
| `stop_job` | Stops safely; the next run carries on |
| `suggest_folder(serial, model)` | `Destination` under `<home>/Moota/<model>` without creating it |
| `choose_folder` | Folder path from the system picker, or `null` when cancelled |
| `check_folder(folder)` | `Destination` for the chosen folder |
| `open_backup_folder` | Opens the folder of the last backup from this run |
| `stop_and_close` | Stops the running job, waits for it to finish, then closes the app |
| `list_backups`, `open_backup(folder)` | Backups found, and one backup's contents |
| `browse(folder, kind, search, page)` | One page of items |
| `restore(serial, folder, kinds)` | Report |
| `export_chats(folder, key)` | Where the export is |
| `find_duplicates(folder)` | Groups, freeable bytes, and changed file count, with `duplicatesProgress` events `{ done, total }` |
| `remove_duplicates(folder, choices)` | Removed count, space freed, `stopped`, and skipped copies |
| `open_iphone_backup(folder, password)` | Contents |

Long jobs send a `progress` event at most ten times a second:
`{ kind, doneFiles, totalFiles, doneBytes, totalBytes, secondsLeft, personal? }`. During personal
data reads, `personal` names the list being read and may include counts for countable work such as
attachments; it does not claim a total for provider reads. File progress keeps the existing fields
and omits `personal`. Tool downloads send
`tool-progress` events: `{ doneBytes, totalBytes }`. Finding duplicates sends
`duplicatesProgress` events: `{ done, total }`. Only one job runs at a time. Closing the window
or choosing Quit (Cmd+Q) during a job holds the close back, emits `close-asked`, and waits for
`stop_and_close` to stop it safely. On macOS the Quit menu item is a custom item so it goes through
the same check (the predefined Quit item calls terminate directly and bypasses `ExitRequested`);
quitting from the Dock or logging out still ends the app at once, which is safe because a copy only
counts after it is checked and moved into place.

Personal kinds run first while the backup folder is locked, followed by app installers when `apps`
is enabled, then ordinary files. A refused personal kind or app list does not stop file copying;
losing the phone or stopping ends the run while preserving completed personal and app results in
the report. `personalLeftOut` names personal kinds the caller did not choose. `Report.apps` is
omitted when apps were not chosen. A backup record counts each failed file, refused or skipped
storage, refused personal kind, personal problem, refused app list, unsaved app, and app-list or
path problem line.

## Screens

White window, one picture, a few tiles, one main button. Moota the elephant runs along the cable
from phone to laptop, in the outfit for the kind of file being copied (`assets/mascot`).

1. **Connect**: waits for a phone and moves on by itself; steps for turning on USB debugging; when
   permission is needed, asks to tap Allow on the phone; when Google's tool is missing, offers
   "Download from Google" without guessing a size.
2. **Ready**: files found by kind and a labeled group of four personal choices (messages, contacts,
   call history, calendar), with a short note that they are read from the phone and saved in the
   backup folder. Nothing is counted for personal data before copying. The main button works when
   any tile is selected, including when the phone has no files. Private Android folders and
   unreadable storage are shown separately.
3. **Copying**: Moota runs along the cable between phone and laptop (the cable is the progress bar,
   filled with `scaleX`). File copying shows percentage, counts (`X of Y files`) and time left.
   Personal copying names the list and shows counts only when both numbers are known; while paused,
   unknown counts are hidden. It does not show file totals or time. Pause. Cable out: the unplugged
   mascot, a visible gap and plug at the phone end, and
   "Plug it back in and it carries on" (or the Tap Allow prompt if permission is needed).
4. **Finished**: how much was copied and checked, with a line for each saved personal list; refused
   lists and their problems are named separately, as are lists the person left out. Any list absent
   from both the saved results and left-out list is named as missing. Personal-only issues say
   "Backed up, except for some things"; file issues say "some files". The notice names only missing
   personal lists, always mentions data kept inside apps, and mentions drafts and picture messages
   not downloaded only when messages were saved. It ends by asking the person to keep the phone as
   it is until they have moved what is missing. Anything skipped, failed, kept private, or left out
   is listed; from step 2, apps whose data Android keeps locked are shown with steps. Never says a
   phone is safe to erase while any is listed. Offers
   "Open backup folder" and "Back up again" (unfinished puts "Back up again" first).
5. **Restore**: pick a backup and a phone, choose what to put back.
6. **Backups**: open one, search, preview, export chats, find duplicates.

Every screen works by keyboard and screen reader, in light and dark, at 720 by 520, and stops its
motion under Reduce Motion.

## Order of work

1. Backup in the app: `tools`, `kinds`, screens 1 to 4.
2. `content`, `personal`, `apps`.
3. `library`, `restore`, screens 5 and 6.
4. `whatsapp`, `duplicates`.
5. `iphone`: existing backups.
6. Phone app for restoring messages and call history.
7. Live iPhone backup, once an iPhone is available to test.

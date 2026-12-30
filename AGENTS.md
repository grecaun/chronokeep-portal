# Instructions for AI agents

These are the rules for changing this repository with an AI agent. If the person you're working for tells you something
different, do what they say.

Chronokeep Portal runs on a small Linux computer, usually a Raspberry Pi, at a race. It connects to RFID readers, saves
every read, and uploads them. It's written in Rust. Portals often run for hours on a battery with nobody watching and no
internet, so losing reads or stopping partway through a race is the worst thing it can do.

## Before you change anything

- Only change what was asked for. If you find something else that's wrong, say so instead of fixing it.
- Treat a reported bug as one example. Fix the one you were asked about, then look for the same mistake elsewhere and
  say where it is.
- A question isn't a request for a change. Answer it, and leave the code alone.
- Ask before choosing how something should work for the user when the request doesn't say. Decide small details
  yourself, and mention them at the end.
- Look for an existing helper, page or test that does something close, and follow it.

## When you're asked to find bugs

However it's worded, being asked to look for bugs means: go through the codebase again looking for bugs, find them but go
over them with the person who asked and propose fixes, and write tests as necessary to verify bugs.

- Don't fix anything until they say which ones to fix.
- Write those tests in a copy of the project, so this one isn't changed.
- For each bug, say what happens, when, and how you'd fix it. Say which ones a test showed and which are only from reading
  the code.

## Needs a plan and permission first

Don't add, change or remove any of these without a plan and direct permission:

- **Commands and messages:** the control socket's commands, replies and notifications, the web page's addresses, and
  what's sent to the Remote API.
- **The database:** tables, columns, indexes, and any query that reads or writes them. The backup file's contents count
  too.

Write a plan that says what would change, why, and what it affects, including older versions and data people already
have. Then wait for a clear yes to that plan. Being asked for a feature or a fix that would need one of these isn't
permission. If you're partway through something and find it needs one, stop and ask.

## Never do these unless you're asked to

- Commit, push, tag, or make a branch or pull request. Being asked once covers that one time only. Leave finished work
  uncommitted, and don't offer to commit it.
- Release or deploy anything, or change the workflows that do.
- Add, remove or update a package.
- Change or delete real data, or use a live server or database for testing. Work on a copy.
- Stop programs you didn't start.
- Reformat code you aren't changing.

Never put passwords, keys, tokens, or real people's names and details in code, tests, commits or logs. Never weaken or
delete a test just to make it pass.

## Finding your way around

| Folder or file | What's in it |
|---|---|
| `src/reader`, `src/llrp` | Connections to Zebra readers, and the messages they use |
| `src/control` | The control socket that other programs use, sounds and stopping |
| `src/database` | The SQLite database |
| `src/remote`, `src/network` | Uploads, heartbeats and saved APIs |
| `src/web` | The web page |
| `src/screen`, `src/buttons.rs` | The optional screen and buttons |
| `src/objects` | Reads, settings and backups |
| `scripts`, and the `.sh` files | Building releases, and installing, updating and removing portal |
| `patches` | A copy of a package with a fix in it. `PATCHED.md` says what changed. |

## Organizing files

- Put a file with others like it, following the folders above and the names already used there. Don't start a new folder
  when an existing one fits.
- Keep files small enough to understand. When one is getting long, look for functions that belong together and move them
  to a helper file named for what they do. Don't split a file only because of its length, or make a new file for one
  small function that fits in an existing one.
- Moving code and changing what it does are separate jobs. Don't mix them, and only move existing code when it's part of
  what you were asked to do.
- If you think something would be better organized another way, or isn't consistent, suggest it instead of moving it.
- A module is a file with a folder of the same name for its parts, such as `remote.rs` and `remote/`. Tests go in a
  `tests.rs` or `tests` folder there, not in the file they test.

## Building and testing

```sh
cargo build
cargo test
cargo test battery_level   # some of the tests
```

- When you run only some tests, check that the number that ran makes sense. A mistyped name can run none.
- Every fix gets a test that fails without the fix, and new features get tests too. Run all the tests before saying
  you're finished.
- The screen, buttons and battery monitor only work on Linux, and other computers skip some of that code. If you change
  it and can't build it for Linux, say so.
- Don't run `install.sh`, `update.sh` or `uninstall.sh` to test them. They change the computer they're run on.

## Rules for this project

- **Losing reads:** a read has to be saved or still waiting to be saved at every point, including when a reader
  disconnects, a save fails or portal stops. Follow the order in the README's section on stopping.
- **Other programs:** desktop, the control app and portal-quit all use the control socket, and are updated separately.
  Don't rename or remove anything they use. The `set_noficiation` command is misspelled in all of them, so leave it that
  way.
- **Database changes**, once the plan is approved: raise `DATABASE_VERSION`, change the table that's created, and add an
  upgrade step. Never change an upgrade step that's been released. Test upgrading from the version before.
- **The battery percentage** comes from measured discharges. Don't adjust it without new measurements.
- **Threads:** never hold a lock while waiting on a reader, the network or another thread.
- Don't edit generated files by hand. Change what they're made from. Here that's `Cargo.lock`.
- Update the README when a setting, command or anything it describes changes.

## Code style

- Write code that's easy to read and easy to test. Shorter is better, but not when it takes a trick that's hard to
  follow.
- Give a piece of code that does one job its own function when it could be used again, tested by itself, or would be
  easier to update there. Look for an existing one first.
- Keep names short, but clear enough that someone checking the code doesn't have to guess what they are. `read_window`
  and `antenna` are good. `rw2` and `reads_waiting_to_be_uploaded_list` aren't.
- Putting the constant first in comparisons is preferred, but not required: `if 0 == count`. Don't change existing
  comparisons just for this.
- When a function builds up an answer, set one `output` variable to a default, fill it in, and return it at the end.
  Returning early from a check at the top is fine.
- Keep nesting shallow. Check for problems first and return early, or move a deep block into its own function.
- Keep comments simple. Say what a function is for and explain hard parts, but don't describe every line.
- Comments describe the code as it is now, not what it used to do or why it was changed.
- Don't silently ignore errors. Print them, and keep going if portal can. If ignoring one is on purpose, say why in a
  short comment.
- Files use Unix line endings (LF), which `.gitattributes` sets. If a file has the wrong ones, change the whole file.
- Handle results with `match` or `if let`, like the code around it. Don't use `unwrap` where a failure could stop the
  program.
- New `.rs` files start with the same license notice as the others. Test files don't need it.
- Tests can be written in whatever style is clearest.

## Committing

- When you're asked to commit, commit on `main`. Check that it's up to date with the server first, and only include the
  work you were asked to commit.
- Pushing a tag makes a release, so only make one when asked.

## When you're done

- If a change makes something in this file wrong, fix it here too. Don't add details that go stale, such as versions and
  counts.
- Say what changed, what you tested, and what you didn't or couldn't test. If a test fails, say so.
- Say when a change needs something else to happen before people have it, such as a deploy or a change to another
  Chronokeep project.

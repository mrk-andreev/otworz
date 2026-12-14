# ADR-0019: Choosing another file from the path in the status bar

- Status: Accepted (requested by the user, 2026-12-14). Narrows the non-goal "project or
  workspace model, file tree" in requirements.md §1. It does not lift it.
- Date: 2026-12-14

## Context

The status bar shows the full path. The user wants to click on a part of it, see what is
in that folder and open another file, as in JetBrains Fleet. That comes close to a file
tree, which is a non-goal.

## Decision

- A click on a part of the path opens a **menu** with the folder that contains it. Folders
  in it open in place. A file opens in a tab.
- It is not a tree view: it goes away after a choice, remembers nothing, watches nothing,
  and cannot create, rename, move or delete anything.
- A folder is read only when the user opens it, in a thread of its own and not on the
  reader thread of a document, so a share that hangs stops neither the window nor the
  text. At most 8 such threads exist at a time.
- At most 10,000 entries of a folder are read, and a menu holds at most about 50,000. The
  menu says if there are more.
- Links stay as they are in the path. Only `..` is resolved, when the file is opened.

## Alternatives considered

- **A file tree at the side:** the non-goal, and it would need watching and state.
- **Only the dialog of the system (Cmd+O, FR-OPEN-8):** exists as well, but is slower for
  a file next to this one.

## Consequences

- With more than 10,000 entries, the shown ones are those that the filesystem returns
  first, not the first by name.
- The last part of Fleet's path is the function under the cursor. Otworz has no such
  part, because its lexers know words and not structure (ADR-0013).

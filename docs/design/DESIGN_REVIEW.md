# Spillway design review

A screen-by-screen visual audit of Spillway, then the redesign that followed.
The redesign is a port of the one already done on Spout, Spillway's sibling
app: same page frame, same controls, same rules, applied to Spillway's screens.
Every state was captured from the real UI running in demo mode (`npm run demo`
and `npm run shots`, made-up data, Edge at 1280 × 820 unless noted).
Before: [`screenshots/before/`](screenshots/before/). After:
[`screenshots/after/`](screenshots/after/). Both folders hold the same 43 file
names.

Mode: **Operate**. Spillway is a tool left running while folders download; the
bar is "trustworthy at a glance", not expression. The redesign keeps the system
font, the two-layer grounds, the translucent sidebar, the springs, the blue
accent (#0a84ff) with amber (#ff9f0a) for work in progress, and the folder
logo. Nothing about behaviour changed: same buttons, same actions, same calls
to the backend, same settings keys.

The scores are one reviewer's reading of the screenshots, not a measurement.
The screens were not re-checked inside the packaged desktop window.

## Scoring

Each screen out of 10 on nine criteria:
**H** hierarchy · **C** consistency · **S** spacing and alignment ·
**T** typography · **K** colour and contrast · **I** iconography ·
**N** information access / navigation · **E** empty and error states ·
**M** motion.

## Before

| Screen | H | C | S | T | K | I | N | E | M | Avg |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Sidebar + status footer | 7 | 6 | 7 | 7 | 4 | 6 | 4 | – | 8 | 6.1 |
| Library, full | 6 | 6 | 6 | 5 | 7 | 5 | 6 | – | 7 | 6.0 |
| Library, empty | 6 | 6 | 7 | 7 | 7 | 7 | 7 | 7 | 7 | 6.8 |
| Add link | 5 | 6 | 5 | 6 | 5 | 5 | 6 | 7 | 7 | 5.8 |
| Transfers, running | 5 | 5 | 6 | 6 | 5 | 5 | 6 | – | 7 | 5.6 |
| Transfers, finished / failed | 5 | 5 | 6 | 6 | 4 | 5 | 5 | 6 | 7 | 5.4 |
| Transfers, empty | 6 | 6 | 7 | 7 | 7 | 7 | 7 | 7 | 7 | 6.8 |
| Uploads | 5 | 6 | 6 | 6 | 5 | 5 | 6 | 6 | 7 | 5.8 |
| Settings | 6 | 5 | 5 | 6 | 6 | 5 | 4 | 6 | 7 | 5.6 |
| Setup | 5 | 6 | 5 | 5 | 6 | 6 | 5 | 6 | 7 | 5.7 |
| Confirms (remove, stop) | 7 | 6 | 7 | 6 | 7 | 7 | 7 | – | 7 | 6.8 |
| Banners (error, resume, clipboard) | 6 | 5 | 5 | 6 | 6 | 6 | 6 | 6 | 8 | 6.0 |
| Dark theme | 7 | 7 | 7 | 7 | 5 | 7 | – | – | – | 6.6 |
| Narrow (940 × 600) | 5 | 7 | 6 | 7 | 7 | 7 | 5 | – | – | 6.3 |
| Wide (1680 × 1000) | 5 | 6 | 5 | 7 | 7 | 7 | 7 | – | – | 6.3 |
| **Whole app** | | | | | | | | | | **6.1** |

### Problems found

**Whole app**

1. Page edges jump between screens. Some screens use 12 px side padding and
   others 16 px, so the title moves a few pixels as you switch.
2. Page widths differ. Uploads, Settings and Setup stop at 768 px while
   Library and Transfers run edge to edge, so on a wide window one screen is a
   narrow column and the next is a stretched sheet.
3. Titles scroll away with the content. On a long screen nothing says where
   you are once you scroll.
4. Nearly every text button carries an icon, and every settings card has a
   tinted icon beside its heading. The icons repeat the word next to them and
   make every button look equally important.
5. Too many blue buttons. Sync is primary on every Library row; Scan, Search
   destination and Download are all primary at once on Add link.
6. Amber, green and red are used as the colour of 11 px text on white, at
   roughly 2–3:1 contrast. Tertiary grey is used for real information (paths,
   counts, file states).
7. Native browser selects and checkboxes sit beside custom controls.
8. Monospace is used as decoration for paths in lists, where it only makes
   them longer.
9. Big "stat tile" grids (five on Transfers, four on Add link and Uploads)
   push the actual list down for a handful of numbers.
10. A CSS variable (`--fill-subtle`) is used but never defined, so some
    surfaces fall back to nothing.
11. "Always dark" in Settings does nothing on a machine set to light: the
    dark colours only exist behind the system preference.

**Sidebar and status footer**

12. The footer only shows the account. From any other screen there is no sign
    that a transfer is running.
13. A fresh install shows a red dot. Not being connected yet is not an error.

**Library**

14. Each row is a strip of loose pieces: name, path in mono, three separate
    figures, then five controls of equal weight.
15. Icon-only buttons have a tooltip but no accessible name.
16. The empty state replaces the whole page, title included.

**Add link**

17. The link field, two note banners, name, destination, the "already have"
    check and the picker are six stacked full-width blocks with no grouping.
18. The Download button scrolls out of view under a long folder tree.
19. On a wide window the left half is used and the right half is empty.

**Transfers**

20. The job name, the status, the job picker and the action buttons are
    spread over three rows before the progress bar starts.
21. Warnings are three different hand-made boxes.
22. "2 bad" is jargon for "2 failed".
23. On a short window the cards above the list squash the list to nothing.

**Uploads**

24. The new-upload form is a tall single column although two of its fields
    are short.
25. Destructive icon buttons (stop, remove) are unlabelled.

**Settings**

26. Save sits in the middle of the page, with three more cards underneath it.
    Nothing shows that there are unsaved changes.
27. Checkboxes for on/off settings, a native select for the document format.
28. Seven cards with no way to jump between them.

**Setup**

29. Links to the Google console run straight into the sentences around them.
30. 14 px text is mixed with the 13 px used everywhere else.
31. The two options are not labelled as alternatives, and the current
    connection state is not shown at the top.

**Banners**

32. Banners are wider than the page content and their close buttons have no
    label.

**Empty states**

33. The icon is large, grey and floating; the three empty screens do not
    match each other.

## Redesign

**Shared frame** (problems 1, 2, 3, 4, 6, 7, 8, 10, 11)

- One `Page` frame for every screen: fixed header with the title, a one-line
  status under it and the screen's actions on the right; the body scrolls
  underneath. 24 px side padding and a 1080 px maximum width everywhere.
- Buttons are text only. Icons are kept for icon-only buttons, which now all
  have a name for screen readers and a tooltip.
- New text colours for amber, green and red that pass on white and on the
  dark ground; the bright versions are kept for dots, bars and fills.
  Information that was tertiary grey is now secondary.
- Drawn select, switch and chip controls replace the native ones.
- Mono is kept for things you type or copy (links, keys, paths in fields, the
  log), not for paths in lists.
- `--fill-subtle` is defined; a forced dark theme now works on a light
  machine.

**Sidebar and status footer** (12, 13)

- Two status lines. The first says what the app is doing (Ready, Downloading
  with the folder name, Uploading) and goes to that screen. The second is the
  account, amber rather than red when not connected, and opens Setup.
- The Transfers item shows an amber count while something is running.

**Library** (5, 14, 15, 16)

- Totals move into the header line. Each row is the name, one line of facts
  and the path. Sync is a quiet button; the four icon buttons are labelled.
- The empty state sits under the title instead of replacing it.

**Add link** (5, 9, 17, 18, 19)

- Scan totals go to the header line. The notes fold into the link card. Name
  and destination share a row.
- One blue button at a time: Scan until there is a preview, then Download.
- The selected size and Download sit in a bar fixed under the picker.
- Tiles become one line of inline figures.

**Transfers** (9, 20, 21, 22, 23)

- Status in the header line, job picker in the header actions. One compact
  summary card: name, destination, buttons, bar, a single line of figures.
- All warnings use the same notice. "N failed" replaces "N bad".
- Filter chips, search and sort share one row. The column scrolls on a short
  window and the list keeps a minimum height.
- The speed graph is hidden when there is no speed to draw.

**Uploads** (9, 24, 25)

- Header line with the count, how many are sending and how many files
  failed. Destination and name share a row. Figures inline; labelled icon
  buttons; only an upload waiting to be resumed gets a blue button.

**Settings** (4, 7, 26, 27, 28)

- "Save settings" lives in the fixed header and turns blue when something
  changed; the header line says "Unsaved changes" or "Saved".
- Sections with plain headings: Speed, Schedule, Storage, Network, Claude
  control, Appearance, Activity log, with a jump bar in the header line.
- Switches for on/off, choice tiles for either/or.

**Setup** (29, 30, 31)

- Connection state in the header line, Sign out in the header.
- "Option A" and "Option B" as two labelled sections. Each console link on
  its own line under its step. One text size.

**Banners and empty states** (32, 33)

- Error, resume and clipboard banners share one notice component, aligned to
  the page column, with labelled close buttons.
- Empty states share one layout with a small tinted icon tile.

## After

| Screen | H | C | S | T | K | I | N | E | M | Avg |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Sidebar + status footer | 8 | 9 | 8 | 8 | 8 | 8 | 9 | – | 8 | 8.3 |
| Library, full | 8 | 9 | 8 | 8 | 8 | 8 | 8 | – | 7 | 8.0 |
| Library, empty | 8 | 9 | 8 | 8 | 8 | 8 | 8 | 8 | 7 | 8.0 |
| Add link | 8 | 9 | 8 | 8 | 8 | 9 | 8 | 8 | 7 | 8.1 |
| Transfers, running | 9 | 9 | 8 | 8 | 8 | 9 | 8 | – | 8 | 8.4 |
| Transfers, finished / failed | 8 | 9 | 8 | 8 | 8 | 9 | 8 | 8 | 8 | 8.2 |
| Transfers, empty | 8 | 9 | 8 | 8 | 8 | 8 | 8 | 8 | 7 | 8.0 |
| Uploads | 8 | 9 | 8 | 8 | 8 | 8 | 8 | 8 | 7 | 8.0 |
| Settings | 8 | 9 | 8 | 8 | 8 | 9 | 9 | 8 | 7 | 8.2 |
| Setup | 8 | 9 | 8 | 8 | 8 | 8 | 8 | 8 | 7 | 8.0 |
| Confirms (remove, stop) | 8 | 9 | 8 | 8 | 8 | 8 | 8 | – | 7 | 8.0 |
| Banners (error, resume, clipboard) | 8 | 9 | 8 | 8 | 8 | 8 | 8 | 8 | 8 | 8.1 |
| Dark theme | 8 | 9 | 8 | 8 | 8 | 8 | – | – | – | 8.2 |
| Narrow (940 × 600) | 8 | 9 | 8 | 8 | 8 | 8 | 8 | – | – | 8.1 |
| Wide (1680 × 1000) | 8 | 9 | 8 | 8 | 8 | 8 | 8 | – | – | 8.1 |
| **Whole app** | | | | | | | | | | **8.1** |

### Before / after

| Screen | Before | After |
| --- | --- | --- |
| Sidebar + status footer | 6.1 | 8.3 |
| Library, full | 6.0 | 8.0 |
| Library, empty | 6.8 | 8.0 |
| Add link | 5.8 | 8.1 |
| Transfers, running | 5.6 | 8.4 |
| Transfers, finished / failed | 5.4 | 8.2 |
| Transfers, empty | 6.8 | 8.0 |
| Uploads | 5.8 | 8.0 |
| Settings | 5.6 | 8.2 |
| Setup | 5.7 | 8.0 |
| Confirms | 6.8 | 8.0 |
| Banners | 6.0 | 8.1 |
| Dark theme | 6.6 | 8.2 |
| Narrow | 6.3 | 8.1 |
| Wide | 6.3 | 8.1 |
| **Whole app** | **6.1** | **8.1** |

### Left as is

Parts of the Spout redesign that were not ported, and why.

- **Violet accent and note logo.** Spillway keeps its own blue and its folder
  logo.
- **Tools screen rename, versions line in the footer, first-run install
  progress.** Spout installs and updates a helper program; Spillway has
  nothing to install.
- **History screen, song grouping (Now / Up next / Finished), sortable song
  columns, the helper's log panel, right-to-left title alignment, wording
  about the helper.** Those screens and that data do not exist here.
- **Toasts.** Spillway has no toasts; it uses banners, which got the same
  treatment. Adding toasts would be new behaviour.
- **Ctrl+1…N shortcuts, a Discard button, an About section, Save disabled
  when nothing changed.** New buttons or new behaviour, outside a visual
  port.
- **Row actions shown only on hover.** Spillway's lists are short, so the
  actions stay visible and are just quieter.
- **Motion.** Unchanged; it already matched.

### Dev tooling

- `npm run demo` starts the UI with a mock backend (`src/demo/`), made-up
  data only. The mock is loaded only in Vite's `demo` mode, so the normal
  build does not contain it.
- `npm run shots -- <folder>` captures every state into that folder. It
  drives a locally installed Edge directly and needs no extra packages; the
  demo server must be running.

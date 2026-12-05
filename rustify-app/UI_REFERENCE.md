# UI reference: Spotify web player, December 2026

These notes are the checklist for the GPUI app. They come from read-only screenshots of open.spotify.com at a 1289×924 window. The screenshots stay out of the repository because they show account data.

Legend:
- **Build**: Rustify implements it.
- **Skip**: not feasible, with the reason given.
- **Later**: feasible, but it waits until the core screens work.

Use Rustify's own accent colour, not Spotify green, along with Lucide icons and a free font (Inter or the system font). Do not use Spotify's logo or wordmark.

## Layout and sizes

- The window background is near-black. Three rounded panels (radius about 8 px, colour about #121212) sit on it with 8 px gaps:
  - library on the left, about 300 px wide;
  - the main view;
  - an optional right panel, about 300 px wide.
- The top bar is about 54 px tall and has no panel behind it.
- The player bar is about 72 px tall, also with no panel behind it, and runs the full width at the bottom.
- When the right panel is closed, a thin collapsed strip with a `<` chevron sits at the right edge. It reopens the Now Playing view.

## Top bar

| Control | Decision |
|---|---|
| App logo (top left) | Build, using Rustify's mark instead of Spotify's |
| Home button (round) | Build |
| Search field "What do you want to play?" with a clear (×) button | Build |
| Browse button inside the search field (right side) | Build: opens Browse all |
| Install App | Skip: we are the app |
| What's New (bell) | Skip: there is no Web API for it |
| Friend Activity | Skip: no Web API |
| Profile avatar menu | Build (see below) |
| Back/forward arrows (desktop app) | Build: route history |

Profile menu:

| Item | Decision |
|---|---|
| Account | Build: opens the browser |
| Profile | Build |
| Recents | Build |
| Support | Build: opens the browser |
| Settings | Build: Rustify settings |
| Log out | Build |
| Set up your Family plan | Skip |
| Download | Skip |
| "Your Updates" feed | Skip: no API |

## Library panel (left)

- Header: "Your Library", with the following controls:
  - collapse toggle (the icon appears on hover), **Build**;
  - "+ Create", **Build**;
  - expand to full width, **Build**.
- Create menu:
  - Playlist, **Build**;
  - Folder, **Skip**: the Web API has no folders;
  - Prompted playlist, **Skip**: no API;
  - Blend, **Skip**: no API.
- Filter chips: Playlists / Artists / Albums / Podcasts (Audiobooks too when there are any), **Build**. The chosen chip shows an × to clear it.
- Search the library (magnifier), **Build**.
- Sort and view control (shows "Recents" with a list icon):
  - sort by Recents, Recently added, Alphabetical or Creator, **Build**;
  - views List, Compact and Grid, **Build**.
- Rows:
  - 48 px square art, round for artists;
  - title, plus a subtitle like "Playlist • owner" or "Artist";
  - pinned items show a small green pin before the subtitle;
  - the selected row is highlighted;
  - hovering the art shows a play button.

  **Build.** Pinning waits on the API and is **Skip** unless it is exposed.
- Liked Songs is always first, with a purple gradient heart tile and the song count.

## Player bar

| Control | Decision |
|---|---|
| Now-playing art, title and artist links, + / ✓ save button (left) | Build |
| Shuffle, Previous, Play/Pause (white circle), Next, Repeat (off/all/one) | Build |
| Progress bar with elapsed and total time; the thumb appears on hover | Build |
| Now Playing view toggle | Build |
| Lyrics | Skip: no public API |
| Queue | Build |
| Connect to a device | Build |
| Mute, then volume slider | Build |
| Mini player | Later |
| Full screen | Later |

## Right panel

Only one of these is open at a time, each with a title and a close (×) button.

- **Now Playing view:**
  - large art, title, artist, save button, ⋯ menu;
  - an "About the artist" card;
  - a credits card;
  - a "Next in queue" card.

  **Build.** The about-artist text is **Skip** if the API doesn't return it.
- **Queue:**
  - "Now playing", then "Next in queue" or "Next from: <context>";
  - when empty: an icon, "Add to your queue", a hint about the track menu, and a "Find something to play" button.

  **Build.**
- **Connect:**
  - the current device, highlighted;
  - the other devices;
  - when there are none: "No other devices found" with help rows;
  - footer links.

  **Build**, listing Web API devices.

## Home

- Chips: All / Music / Podcasts / Audiobooks, **Build**.
- A shortcut grid of 8 compact tiles in a 4×2 grid: art on the left, bold title. Hovering shows a play button. **Build**.
- Shelves:
  - each has a title, an optional small caption above it (e.g. "Made For"), and "Show all" on the right;
  - each holds a single row of square cards about 145 px wide;
  - artist cards are round;
  - a card has art, a title, and a two-line grey subtitle;
  - hovering shows a play button at the art's bottom right.

  **Build.**
- A "New release from <artist>" feature card: big art, play button, + save. **Build** if the data is available.

## Search

- An empty query shows "Browse all": a 4-column grid of coloured category tiles with a tilted cover. **Build**. Colours come from the category data or a hash.
- With a query:
  - chips: All, Songs, Playlists, Albums, Artists, Podcasts & Shows, Profiles, Audiobooks, **Build**. "Genres & Moods" is **Skip**.
  - The All tab shows:
    - a top-result card (art, name, type, Follow/Following, play button);
    - "Featuring <artist>" playlists;
    - mixed rows tagged Album/Playlist/Song with a +/✓ button;
    - more shelves.

    **Build.**
  - "Music videos", **Skip**.

## Playlist, album and Liked Songs pages

- Header:
  - a gradient from the art's dominant colour down to the panel colour;
  - 232 px art;
  - type label ("Playlist", "Public Playlist", "Album");
  - a huge bold title (about 72–96 px; shrinks for long titles);
  - a meta line: owner avatar + name • year • N songs, total duration (plus "N saves" for playlists, and collaborator avatars).
- Action bar:
  - a big Play button in the accent colour;
  - a small preview art button on albums and playlists, **Skip**: video previews;
  - Shuffle, **Build**;
  - Add to library (+ / ✓), **Build**;
  - Download, **Skip**;
  - Invite collaborators (own playlists), **Skip**: no API;
  - ⋯ menu, **Build**;
  - on the right, a "List"/"Compact" view toggle, **Build**.
- Own playlists add a row of buttons:
  - "+ Add", **Build**: opens a "Find more songs" search;
  - "Mix", **Skip**;
  - "Name and details", **Build**: edit dialog.
- When the header scrolls away, a sticky bar appears with the play button and the title.
- Track table columns:

  | Column | Shown on |
  |---|---|
  | # | all |
  | Title (art 40 px, title, artist links; an "E" badge for explicit, a ▶ badge if it has a music video) | all |
  | Album | playlists and Liked Songs |
  | Added by | collaborative playlists |
  | Date added (relative, e.g. "11 hours ago"; absolute when older) | playlists and Liked Songs |
  | saved ✓ | all |
  | ⏱ duration | all |

  - Album pages drop the Album and Date columns and show no art.
  - Hovering a row: the number turns into ▶, and a ⋯ button and a + / ✓ button appear.
  - A single click selects the row; a double click plays it.

## Artist page

- A full-width banner image with the name in huge bold type.
- "Verified" badge, **Build** if the API exposes it.
- "N monthly listeners", **Skip** unless it is available.
- Action bar:
  - Play, **Build**;
  - Shuffle, **Build**;
  - Follow/Following pill, **Build**;
  - ⋯ menu, **Build**.
- Popular: five tracks with play counts and a "See more" link.
- Discography shelf with chips (Popular releases / Albums / Singles and EPs) and Show all.
- "Featuring <artist>" and "Fans also like" shelves.

## Context menus

Track (right-click or ⋯):
- Add to playlist ▸ (searchable submenu), **Build**;
- Save to / Remove from Liked Songs, **Build**;
- Add to queue, **Build**;
- Exclude from your taste profile, **Skip**;
- Go to song radio, **Build** if recommendations work in Dev Mode, otherwise **Skip**;
- Go to artist, Go to album, **Build**;
- View credits, **Later**;
- Share ▸ Copy link, **Build** (clipboard);
- Open in Desktop app, **Skip**.

Album ⋯:
- Add to / Remove from Your Library, **Build**;
- Go to artist radio, same rule as song radio;
- Add to playlist ▸, **Build**;
- Share ▸, **Build**.

Own playlist ⋯:
- Remove from profile, **Build** if the API allows it;
- Edit details, **Build**;
- Delete (unfollow), **Build**, with a confirm step;
- Make private / public, **Build**;
- Invite collaborators, **Skip**;
- Exclude from taste profile, **Skip**;
- Move to folder ▸, **Skip**;
- Share ▸, **Build**.

Menus are rounded (about 4 px), colour about #282828, with icons on the left and shortcut hints on the right (P, L, R, S, ⌥A). A submenu opens to the side.

## Keyboard shortcuts seen

| Key | Action |
|---|---|
| P | Add to playlist |
| L | Save to library |
| R | Radio |
| S | Share |
| ⌥A | Go to artist |
| ⌫ | Delete playlist |
| Space | Play/pause |
| ⌘K | Search |

## Data loading

Revisiting a page must not show a spinner. In the druid app, going from an album back to its artist reloads everything.

- Keep loaded pages in an in-memory cache keyed by Spotify URI. Show the cached copy at once and refresh it in the background.
- Keep each history entry's loaded data and scroll position, so Back and Forward are instant.
- Consider prefetching a page when its link is hovered.

Research how the Spotify web player does this before building it. The work is planned for after the main screens exist.

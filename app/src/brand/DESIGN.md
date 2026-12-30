# Dogged design system

The rules for every Dogged client. Tokens are in `tokens.css`, components in `base.css`. App CSS is layout only and never hard-codes a colour, size or duration. This replaced Margin in this app on 28 December 2026; Margin releases no longer apply here.

## The idea

A road before sunrise. The app holds one line that runs through the day: dashed yellow is still owed, solid white is done.

## Laws

1. Yellow means the person owes something: an open debt, an approval, a call. The head of Today is a yellow field until the last debt of the day is paid. Two quiet exceptions carry the brand: the mark at night, and the place the person is in the navigation. Nothing else decorates.
2. Shape carries the state before colour does: dashed is owed, solid is done, red is failed, grey expects nothing.
3. One yellow button per screen, always the action that settles the debt. Every other button is ink or outlined.
4. The road stays asphalt in both modes.
5. The stop bar appears only while the agent is blocked until the person answers.
6. Nothing celebrates. Finished work turns white and goes quiet.
7. Only the mark moves by itself, and only the visible one. Everything else moves in answer to the person. All of it stops under reduced motion.
8. Red is for failure and destruction, green for something checked.

## The mark

- The stare, the double G of doGGed with one brow, is the logo and the agent's face. Its live poses are idle, listening, thinking, speaking and calling (`app/src/mark.js`).
- Under 24 px, and in the Android status bar, only the eyes are used.
- Inside the app it is yellow at night and ink by day; it is in asphalt on yellow for the app icon and the call.
- `app/icon.svg` is the source of every icon; `app/build-icons.sh` regenerates them.

## Type

- Overpass for everything read, Overpass Mono for times, measures and code.
- Painted words (`.paint`) are Overpass Black stretched to 175%, one line, four words at most, once per screen.

## Controls

- Refresh is an icon (`.m-btn--icon`) beside the title, named for screen readers.
- What is on or off is a switch (`.sw`, a button with `aria-pressed`); its row says what it does and never repeats On or Off.
- What opens in place is a `details` whose chevron turns down.
- Memory files and activity are named in words; the path stays under a file's heading.

## The chat

- What the agent did is one grey line above its answer; it unfolds into its steps, and each step into its command, output or edit.
- Steps run along a thin road: dashed while one runs, solid once done, red when failed.
- A chat in the list carries the same line: dashed while it works, solid when an answer waits to be read.
- The composer is one box: files on top, words, then model, voice and send. Send becomes Stop while the agent works; messages waiting their turn sit above the box.
- An approval is decided under the reply that asked for it.
- Ctrl+K reaches every screen, chat and memory file. The palette and the toast are the only things that float.

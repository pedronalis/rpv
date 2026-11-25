# Subtitle looks in the settings: saving and testing (24/11)

## Saving one look against a file other players also write

- `sub_style::put` edits the file as it is now (read, edit, rename under the folder lock that
  `settings::replace` already takes), never the player's in-memory list.
- It refuses, leaving the file as it was, when the new name is another look's
  (`AlreadyExists`) or the look being changed is gone (`NotFound`). Without that, a stale list
  silently overwrote a look saved by another window, or brought back one it had deleted.
- After any put, refused or not, the player reloads the list, so the next free name is picked
  from what the file holds. A write that worked but could not be read back still counts as
  saved; only the list is patched by hand.
- Names are free only if no look shows that name in any interface language (the player's own
  looks have one name per language).

## Name field with an input method

- While the input method composes (`Ime::Preedit` non-empty), every key belongs to it:
  Enter, Esc and Backspace must not reach the name field.
- `Ime::Disabled` clears the composed text; starting a new edit resets the composing flag.
- The edit ends whenever the page of looks is not showing (panel closed, file opened, end of
  the episode), checked once per loop turn, or it keeps swallowing the player's keys.

## Live check in the isolated Hyprland

- Bind the test config and state folders (`hypr-isolado up … --bind <cfg> --bind <state>`);
  otherwise a save fails with "Read-only file system" and looks like a player bug.
- The player window there is not fullscreen: about 20 px of border and the bar at y≈1331 on
  2560x1440. Take a shot after every click and read the coordinates from it instead of from
  the `--ui-test` captures.
- "q" typed into the name field must stay text: check that the player is still running after
  typing it.

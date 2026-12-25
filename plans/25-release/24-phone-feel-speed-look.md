# 25/24 — Phone: native feel, speed and character

**Status:** Started 2026-12-25; investigating and drawing directions. **Required for 0.25** (user, 2026-12-25), so 09 waits for it.

User request (2026-12-25): "Make the phone UI much much better please". Asked what bothers them most, the user chose:
it doesn't feel native (motion, scrolling, gestures, keyboard), it is slow to open or laggy, and it looks plain or boxy.
They did **not** choose density, readability or missing features. This follows yesterday's approved redesign
([18](18-rune-visual-polish.md)); another round of general polish is not the answer.

Scope: Rune's phone client (PWA first, since the user uses it; iOS shares the code). Existing screens and flows only; a new
phone capability still needs the user's approval ([mobile scope](../05-mobile-and-design.md#mobile-scope)).

## Steps

- [ ] 24.1 **Speed, measured first.** Cold and warm start of the PWA, download size, time to first useful screen, frame
  times while scrolling and streaming. Fix the largest measured costs; record before and after.
- [ ] 24.2 **Feel, inventory first.** Page push and back that follows the finger, sheets that drag closed, scrolling with
  momentum and edge behavior, press feedback, keyboard movement. What Rune already offers, what is missing.
  - Inventory done 2026-12-25: the pinned framework already offers finger-following drags, velocity, sheets and live
    transforms; the phone does not use them. Back only triggers on release, pages switch instantly, menus have no drag.
  - [ ] 24.2a Push/back that follows the finger, kept list positions, collapsing title, touch feedback (branch
    `25/phone-feel`)
  - [ ] 24.2b Session and project menus as sheets that drag closed
  - [ ] 24.2c Keyboard: conversation keeps its place, dismissing by dragging
  - Not planned: swipe actions on rows. They would be a new interaction and need the user's approval.
- [ ] 24.3 **Look: two directions as mockups**, reviewed by the user before any building.
- [ ] 24.4 Build the chosen direction with 24.2's motion, in small steps with disjoint files.
- [ ] 24.5 Check on the user's phone over the PWA; list what only a device can show.

## Acceptance

- Measured start and scroll numbers before and after, on the same machine and build settings.
- The user picked the direction and tried it on their phone.
- Reduced motion, larger text, light and dark, 320–430 pt still work; desktop is unchanged.

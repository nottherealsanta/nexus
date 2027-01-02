# 13 — Pasted-image preview must never crop (Rune + TUI)

**Wave B** (after 00; nexus-rune branch rebases onto 11 before merging). Parallel with 02, 03, 05, 12. Small.

## User report (2026-12-20)

> If the ratio is weird, the image preview when I click on the image I've pasted into the composer clips the left and
> the right. That should not happen.

Evidence: a pasted 2000×249 screenshot (very wide, ~8:1). Clicking its composer thumbnail opens **Mark up Image A**;
the picture area shows a box of roughly 2.4:1 with the image cropped on both sides (text cut mid-word at left and
right edges), instead of the whole image letterboxed.

## Current code

- Thumbnail press → `crate::image_edit::open_for` (`nexus-rune/src/compose.rs:2003`).
- Dialog: `nexus-rune/src/image_edit.rs:255–` `dialog()`: `edit.fitted_rect(ROOM_W, ROOM_H)` → picture element at
  `.absolute(fx, fy).size(fw, fh)` with `picture.pixels_fit(preview.pixels(), rune::SurfaceFit::Fill)` (l.269);
  strokes canvas pinned over it; drag points normalised to the picture box.
- `fit_rect` (l.113–125) is a correct contain-fit **given correct natural dimensions**: `scale = min(rw/nw, rh/nh)`.
  `natural` comes from `natural_dimensions(data_url)` (l.141) at open (l.46–60).
- TUI equivalent: `nexus-tui/src/render.rs:14437` (`Mark up {name}` annotation view).

## Hypotheses to test (in this order; stop at the one that reproduces)

1. `natural` is wrong for this image (e.g. `natural_dimensions` reads a different size than the decoded preview —
   a downscaled/clamped preview, a JPEG/HEIC header path, or Retina 2× screenshots), so the box gets the wrong
   aspect, and `SurfaceFit::Fill` then **covers** (crops) instead of stretching.
2. `SurfaceFit::Fill` in rune means "cover"; the box aspect is right but rendering crops. Use the contain variant
   (or size the preview to exactly the box) instead.
3. The dialog's `.fit()` / max height shrinks the room after `fit_rect` used `ROOM_W × ROOM_H`, clipping the
   picture; compute the fit from the actual room.

Reproduce with a unit test using `sample_png_url(2000, 249)` (and 249×2000, 1×1, 4000×3000) that asserts the
picture box aspect equals the image aspect within 1 px and lies inside the room; plus a Rune `--snap`/live
screenshot of the dialog with the wide image.

## Fix (decided)

The whole image is always visible: contain-fit, letterboxed on the room's background, centred; strokes map to the
image's own pixel space (saving must still produce the image at its natural size with strokes in the right place).
Check the other image previews that use the same pattern and fix them the same way if they crop: the composer
thumbnail may stay a cover-crop (it is a thumbnail), but any **full preview** (timeline image open, image viewer,
browser screenshot preview) must not crop. TUI: same rule for its markup view.

## Done when

- Tests for wide, tall, tiny and large images pass in both clients; before/after screenshots of the wide image in
  the Mark up dialog (Rune) and the TUI equivalent; saving a stroke on the wide image lands where it was drawn.
- `cargo test` both clients green; merged, pins bumped.

## Done (2026-12-20)

- Root cause: Rune's dialog drew the preview with `SurfaceFit::Fill` (cover), and `natural_dimensions` only read
  PNG and GIF headers, so attached JPEG/WebP images fell back to a 400×300 box of the wrong aspect.
- Rune `defbbf1`: contain-fit the preview (`SurfaceFit::Fit`), read JPEG/WebP headers and use the decoded preview
  size as fallback; natural-pixel stroke saving covered by a pixel-checked 2000×249 test.
- TUI `56c536a`: non-live Mark up view centres the contained picture and maps strokes to the centred image;
  wide/tall/tiny/large fit and stroke mapping tests.
- Full `cargo test` green for TUI; Rune green except the unrelated `wake_elsewhere_keeps_the_blinking_dark_blue_dot_grid`
  flake in `headless_smoke`, which passes alone.

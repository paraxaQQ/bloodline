# zoom

Per-tab page zoom in the shell. `src/app.rs` is the source of truth for the steps, shortcuts, status label and viewport sizing; `src/cdp.rs` owns the device metrics sent to the engine.

## behavior

- every tab carries a zoom factor, default `1.0`. new tabs start at 100%.
- `ctrl+=` or `ctrl++` zooms in one step, `ctrl+-` zooms out one step, `ctrl+0` resets to `1.0`.
- the shortcuts are consumed by the shell before page input, so they do not reach the page. zoom is per tab; switching tabs applies the active tab's zoom immediately.
- the status bar appends the percentage (for example `125%`) while the active tab is not at 100%. at 100% nothing is added.
- steps: `0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0`.
- bounds clamp at `0.5` and `3.0`. a factor that is not an exact step snaps to the nearest step before moving. labels round to the nearest integer percent.

## viewport and hiDPI mapping

- `viewport_metrics` in `src/app.rs` turns the logical page rect, `pixels_per_point` and the tab zoom into `(width, height, scale)`:
  - `width = round(rect.width / zoom)`, `height = round(rect.height / zoom)`, minimum 1. these are CSS pixels.
  - `scale = pixels_per_point * zoom`.
- `Cmd::Resize { width, height, scale }` carries all three. `Conn::viewport` stores the triple and sends it as `Emulation.setDeviceMetricsOverride` with `deviceScaleFactor: scale`, `mobile: false`, for every session (and for sessions attached later or reattached).
- the physical output is `width * scale = rect.width * pixels_per_point` pixels, so the rendered page fills the same physical rect at any zoom while the CSS layout reflows at `rect / zoom` (the same way browser page zoom works).
- before this, the shell sent physical pixels (`rect * pixels_per_point`) with `deviceScaleFactor: 1.0`. on a 125% or 150% display the CSS viewport was that much too wide and pages laid out too wide and looked zoomed out.
- zoom changes, tab activation and reconnect clear `last_viewport`, so the resize is sent immediately. `last_viewport` also includes `scale`, so a scale change alone triggers a resize.

## persistence

- `session.json` version 2 stores `zoom` per tab and the active tab. session restore, reconnect restore and reconnect tab restoration keep per-tab zoom by tab position.
- `ctrl+shift+t` reopens a closed tab with the zoom it had when closed.
- zoom is not sent to the engine as a separate CDP command; only the device metrics change.

## input mapping

- pointer and wheel coordinates map from the egui page rect to `Tab::css_w` / `Tab::css_h`, which come from the screencast frame metadata (`deviceWidth`, `deviceHeight`), falling back to the rect size. this maps rect fractions onto the CSS viewport the engine reports, so mouse input follows zoomed and reflowed layouts, and keyboard, find, copy and paste are unaffected.

## limits

- shortcuts only: there are no zoom buttons, menu entries or per-site zoom settings.
- the pixel dimensions and metadata the engine returns for screencast frames under a non-1 `deviceScaleFactor` depend on the engine. the shell draws the decoded frame into the page rect regardless.
- zooming out below 100% lets the CSS viewport grow past the window; very large viewports cost more to render in the engine.

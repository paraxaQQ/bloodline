# zoom

Per-tab zoom scales the active page inside the shell viewport. `src/app.rs` is the source of truth for steps, shortcuts, the status label and viewport sizing.

## behavior

- each tab has its own zoom factor, default `1.0`. new tabs start at `1.0`.
- `ctrl+=` or `ctrl++` increases one step. `ctrl+-` decreases one step. `ctrl+0` resets to `1.0`.
- steps: `0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0`.
- bounds clamp at `0.5` and `3.0`.
- status bar appends `NN%` when zoom is not `1.0`; it is hidden at 100%.
- zoom is per-tab memory only. it is not persisted across restart or applied to new tabs.

## viewport mapping

- viewport CSS size sent to the engine: `width = round(rect.width / zoom)`, `height = round(rect.height / zoom)`, minimum 1 CSS pixel.
- `deviceScaleFactor`: `pixels_per_point * zoom`.
- this keeps the rendered output covering the same physical rect while CSS layout reflows as zoom changes.
- switching tabs and changing zoom invalidates the last viewport and triggers a resize.
- input coordinates map through the engine's reported CSS viewport size, so mouse input follows the zoomed layout.

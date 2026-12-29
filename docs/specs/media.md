# media playback

Design for HTML `<audio>` and `<video>` playback in bloodline. Today the engine has no media decode and the shell has no audio output. The engine streams whole-viewport jpeg frames through `Page.startScreencast` at about 30 fps (damage-driven, no timestamps, no audio), and the shell decodes them on a dedicated thread into egui textures (`src/cdp.rs`, `src/app.rs`). The engine runs under WSL on Windows, or on a remote host behind an ssh tunnel, while audio devices and GPU hardware live on the Windows machine running the shell. That split drives every decision here.

## current limits

- engine 0.1.12 does not decode audio or video. There is no `HTMLMediaElement` playback path, no decoder, no audio device.
- screencast frames carry no presentation timestamp, no damage rect, and no alpha. Frame delivery is acked after jpeg decode and bounded by `maxFramesInFlight: 2`.
- the engine has no audio channel, no media control surface, and no CDP `Media` domain.
- the shell has no audio device, no codec crates, and only a jpeg decoder.

## where each piece lives

| concern | owner | why |
| --- | --- | --- |
| DOM and JS `<audio>`/`<video>` API, events, controls state | engine | layout, focus, DOM, and user activation are engine-owned. The shell must not reimplement them. |
| network fetch, cookies, CORS, redirects, `Range` requests | engine | engine owns the page's network stack and credentials. The shell has no cookie jar and cannot bypass CORS. |
| container demux, decode, seek mapping | shell media helper | codecs, hardware decode, and OS codec APIs exist on the Windows host, not in the Blood engine or WSL. |
| audio output, A/V clock, drift correction | shell media helper | the audio device is on the host. The audio clock must be the master clock. |
| video surface placement, clipping, occlusion info | engine reports geometry, shell composites | engine knows layout. Shell owns the window, GPU textures, and frame pacing. |
| video presentation | shell overlay via egui texture (later shared GPU texture) | jpeg screencast cannot carry 60 fps video or preserve A/V timing. |
| media controls UI | engine renders in page pixels, shell forwards input | focus, keyboard activation, and scroll behavior stay consistent with the page. Shell draws only chrome-level affordances (tab audio indicator, global mute). |
| text tracks (WebVTT) parsing and timing | engine | cue timing follows the media timeline state that engine already owns. |
| caption rendering over the video surface | shell overlay | engine pixels sit below the video overlay, so captions drawn by engine would be hidden. |
| fullscreen and tab-mute | shell decides, engine lays out | fullscreen is a window/layout negotiation. Tab audio indicators belong to the shell tab strip. |

## approaches compared

### (a) engine decodes and renders into page pixels

The engine links software decoders (FFmpeg, libvpx, dav1d, Opus) and paints decoded frames into the page surface. Audio would still have to leave the engine process because the engine has no device and may run in WSL or on another host.

- video reaches the shell only by being composited into the viewport jpeg. At 225 KB per 1280x800 frame, 30 fps already costs about 54 Mbps before base64; 60 fps video doubles that and every video frame invalidates the whole viewport.
- jpeg is lossy and 4:2:0; text and UI edges around the video degrade every frame. Frame timestamps and damage rects do not exist, so A/V sync would depend on websocket jitter and shell decode time.
- every video tick becomes engine damage, so a playing video keeps the engine repainting, encoding, and shipping full frames for the whole window.
- the engine is written from scratch in Blood and is pre-alpha. Adding FFmpeg bindings, a threaded decode pipeline, and audio muxing to it is the most invasive option and duplicates work the host OS already provides.
- audio still needs a compressed or PCM stream to the shell, so a media channel is needed either way.

Verdict: reject as the primary path. It is useful only as a fallback still (poster or last frame) if a separate surface cannot be drawn in some state.

### (b) shell player overlay driven by page geometry

The shell discovers media URLs, fetches them itself, and plays them in a native overlay aligned to the element rect.

- fetch is not duplicable safely: cookies, origin-bound credentials, CORS preflights, redirects, and `Range` behavior live in the engine. The shell would need to proxy every request through the engine anyway.
- MSE has no URL to fetch. Page JS appends buffers to `SourceBuffer`; only the engine sees those bytes.
- geometry is not enough for general compositing: transforms, border radius, clips, opacity, filters, `object-fit`, and z-order with page content above the video all break a plain overlay. Input hit-testing also has to be reconciled because the overlay sits above the page texture.
- decode and output on the host are still right. What is wrong is moving page semantics into the shell.

Verdict: reuse its host-side decode and audio, keep page semantics in the engine.

### (c) hybrid with a shell-side media helper (chosen)

The engine keeps the web-facing contract: element state, resource loading, `Range` and CORS, timeline, controls, tracks, autoplay rules. A `bloodline-media` helper process on the shell host receives media bytes from the engine, demuxes, decodes, drives the audio device and A/V clock, and returns video frames and clock updates. The shell composites video frames into the page area as an overlay placed from engine-reported geometry.

- codecs, hardware decode, and audio output stay on the host that has them.
- bad codec input can crash the helper without taking down the shell or the engine.
- engine changes stay small enough for Blood: media element surface, byte source, layout/visibility reporting, timeline mirror, controls, tracks.
- cost: a new IPC boundary and a geometry/occlusion problem that is genuinely hard to make pixel-perfect. The spec treats occlusion as a bounded first version, not a solved problem.

## architecture

```
page JS <-> engine (Blood, DOM/JS/network)
              |  CDP Media domain (JSON) + binary media frames (websocket)
              v
        shell cdp.rs <-> shell media controller (egui side, non-blocking)
                              |  framed local IPC (named pipe, dev fallback loopback TCP)
                              v
                     bloodline-media helper (Windows)
                       demux -> decode -> A/V clock -> WASAPI audio
                       decoded video frames -> shell texture -> egui overlay
```

### engine responsibilities

- implement `HTMLMediaElement` enough for JS: `src`, `load()`, `play()`, `pause()`, `currentTime`, `duration`, `paused`, `ended`, `volume`, `muted`, `loop`, `readyState`, `networkState`, `buffered`, `seekable`, and the usual events.
- fetch the resource with the page's network stack, honoring credentials and CORS, issuing `Range` requests when the helper asks for a byte range.
- enforce autoplay rules using real user activation from `Input.*` (muted autoplay allowed; unmuted play without activation rejects with `NotAllowedError`).
- lay out the element. For video surfaces report rect in CSS pixels, viewport size, zoom, `object-fit`, `object-position`, opacity, visibility, and a coverage/occlusion verdict. Paint a placeholder (poster, or a flat letterboxed block) into page pixels so the jpeg stream still looks right when no overlay is drawn.
- render native controls into page pixels (`controls` attribute), handle clicks and keyboard through the normal input path, and report state changes so the controls stay in sync with the helper clock.
- parse WebVTT text tracks, track active cues, and send cues plus styling hints to the shell for overlay rendering.
- own the timeline mirror: JS-visible `currentTime` is fed by clock reports from the helper, not by an independent timer.

### helper responsibilities

- accept an open request with mime hint and byte source, probe and demux containers (WebM/Matroska, Ogg, WAV/FLAC first; MP4 through the OS path), and request more bytes or specific ranges from engine.
- decode audio and video, keep bounded queues, and never let the socket or IPC reader block on decode.
- own the audio device (WASAPI shared mode, 48 kHz stereo mix format, resample and downmix as needed) and the media clock. Audio position is master. Video frames are scheduled against the audio clock and dropped or held within a small tolerance before resync.
- output decoded video frames with presentation timestamps. Start with NV12/I420 buffers over IPC and convert in the shell; move to a shared D3D11 texture when the shell renderer supports it.
- on underrun, pause the clock and report buffering instead of playing gaps. On severe clock drift against the engine timeline, adopt the helper clock; it is the audible truth.
- no network access, no cookie access, no persistence. It only sees bytes and control messages the shell passes it.

### shell responsibilities

- `cdp.rs`: route `Media.*` events and commands per tab, plus binary media frames. Never block the tokio task on decode, audio, or the UI. Add a `Cmd`/`Event` family for media state and send helper streams through a dedicated channel, mirroring the jpeg decoder pattern.
- media controller (new module): player registry keyed by player id and tab id, helper process lifecycle, command forwarding, state snapshots for UI, tab audio indicators, global mute, per-tab mute, cleanup on tab close, navigation, and reconnect.
- video overlay: draw the active tab's video surface as an egui image over the page texture using the engine rect mapped through the same zoom and CSS-to-screen transform already used for link and selection overlays (`css_rect_to_screen` in `src/app.rs`). Hide the overlay when the engine reports invisible, fully clipped, or occluded.
- shell-owned input shortcuts (mute, fullscreen exit) must not steal keys from page controls. Clip overlay to the page area; toolbar, dialogs, menus, and side panel always draw above it.

## protocol additions

New CDP-style domain `Media`, session-scoped like `Page`. Method and event names are proposals; the engine side must confirm they fit Blood's codegen.

Events from engine:

- `Media.playerCreated { playerId, kind: "audio"|"video", src, hasControls, autoplay, loop, muted, preload }`
- `Media.playerState { playerId, state: "idle"|"loading"|"buffering"|"playing"|"paused"|"ended"|"error", durationMs, currentTimeMs, buffered: [[startMs,endMs]], seekable, volume, muted, playbackRate, loop, error? }`
- `Media.surface { playerId, rect: {x,y,w,h}, viewport: {w,h}, zoom, visible, covered, objectFit, borderRadiusPx, opacity }` sent on layout changes and throttled scroll/zoom; rect is in CSS pixels at zoom 1 with viewport origin, matching the existing overlay coordinate convention.
- `Media.audioOutput { playerId, active: bool }` for tab indicators; `Media.cues { playerId, cues: [{startMs,endMs,text,line?,position?}] }`.
- `Media.sourceOpened { playerId, streamId, mime, totalBytes?, seekable }` once the engine starts streaming bytes for a player.

Commands from shell:

- `Media.play`, `Media.pause`, `Media.seek { playerId, timeMs }`, `Media.setVolume`, `Media.setMuted`, `Media.setLoop`, `Media.selectTextTrack`, `Media.requestFullscreen`, `Media.exitFullscreen`. JS remains the source of truth; shell commands go through the engine so the element fires the same events as page-initiated calls, and only shell-level actions (tab mute) touch the element directly.
- `Media.clock { playerId, positionMs, playing, buffering }` from shell to engine after helper reports, so `currentTime` and events (`timeupdate`, `ended`, `waiting`, `playing`) advance from real playback.
- `Media.requestRange { playerId, requestId, offset, length }` from shell (relaying helper) to engine. Engine fetches with `Range` and the page's credentials, then streams bytes back.
- `Media.close { playerId }` for teardown.

Binary frames on the existing websocket, JSON control unchanged:

- one binary websocket message per chunk: version u8, kind u8, playerId u32, requestId u32, sequence u32, payload bytes.
- kinds: media bytes for a stream request, end-of-stream marker, abort/error marker. Base64 inside JSON is not acceptable for video bitrate; a binary frame path (or a second websocket if the engine's parser cannot take binary frames) is required. Need to confirm with the engine whether its websocket server accepts and emits binary frames. Over an ssh tunnel this is still one TCP stream and works unchanged.

Ordering and backpressure: engine does not push media bytes faster than the helper consumes. Shell sends credits or a simple `Media.window { playerId, bytes }` per stream. A slow helper stalls the fetch, not the tokio task.

## codec and licensing plan

Bundling decisions are separate from architecture because they carry legal weight.

- royalty-free tier (ship by default): Opus and Vorbis audio in WebM/Ogg, FLAC and PCM/WAV, VP8/VP9 video in WebM, AV1 video via a dav1d-derived or rav1d decoder. Libraries: libopus (BSD), libvorbis/lewton (BSD), FLAC, libvpx (BSD), dav1d (BSD). These need no per-unit patent royalties from the implementer in the common view; AV1 has a patent pool dispute (Sisvel) but AOMedia's license is royalty-free. Still a legal review item before shipping binaries.
- OS codec tier (most of the real web): H.264 and AAC in MP4, plus MP3, through Windows Media Foundation in the helper. The codecs come with Windows; bloodline does not redistribute them. Hardware decode through Media Foundation/D3D11 is the natural path here. This is how a Windows-only shell gets mainstream sites working without shipping codecs. MP4 demux has to work for both tiers; symphonia is MPL-2.0 and fine as a library if we accept the weak-copyleft file-level terms, otherwise use an MP4 demuxer crate or Media Foundation's source reader.
- do not ship FFmpeg by default. LGPL/GPL linkage and patent exposure (H.264, AAC, and others) conflict with the project's MITNC distribution and build simplicity. If a dev-only tool needs FFmpeg to generate test fixtures, keep it in `tools/` and out of the binary.
- H.264/AAC software decoders bundled in-process would require MPEG LA/Via LA licenses. Do not do it unless someone owns that decision.
- build burden: libvpx, dav1d, and libopus are C with meson/nasm or cmake builds on Windows. That is real maintenance. Prefer pure-Rust decoders where quality is acceptable (lewton, symphonia, rav1d, opus bindings) and OS codecs for H.264/AAC, even if the royalty-free set is initially WebM/Opus/Vorbis/FLAC/WAV only and VP9/AV1 follow.

## scope tiers for web platform features

- MSE: not in phase 1. Later, the engine owns the `MediaSource`/`SourceBuffer` JS objects and appended byte ranges; the helper owns demux and buffering. This is required for YouTube-style players and most adaptive streaming (hls.js, dash.js). It is a substantial second project on its own and needs engine JS work plus a helper buffering model.
- EME / DRM: non-goal. Widevine, PlayReady, and FairPlay need a licensed CDM binary and a protected pipeline; a CDM cannot be reimplemented, and the engine has no sandbox. Implement `navigator.requestMediaKeySystemAccess` to reject with `NotSupportedError` so players fall back or show their unsupported message. Do not pretend otherwise. DRM would only be considered as a separate integration with an OS or vendor CDM behind a protected output path, which contradicts the current engine design.
- WebAudio: non-goal initially. `<audio>`/`<video>` must not depend on it. Later option: `AudioContext` with `decodeAudioData`, `AudioBufferSourceNode`, `GainNode`, destination only, with the graph rendered in the helper and PCM mixed there. Games and audio apps are out of scope until basic playback is solid.
- captions and tracks: WebVTT text tracks only (no in-band CEA-608/708 or SRT). Shell renders cues over the video surface from engine cue events.
- Picture-in-picture and media session: non-goal.

## playback semantics

- native controls: engine-rendered in page pixels for `<video controls>` and `<audio controls>`, driven by engine state mirrored from helper clock. Fullscreen uses the existing viewport resize path: engine lays the video element out to the full page area, shell hides the overlay chrome and positions the overlay to the page rect. Engine reports `fullscreenElement` as usual for JS.
- background tabs: audio keeps playing; video decode pauses when the tab is not active and resumes from the audio clock when activated. This is a product choice and can be revisited.
- audio-only elements have no surface and no overlay; the shell shows a speaker indicator in the tab strip and a global mute toggle in the menu.
- occlusion: first version treats any element painted above the video, any non-axis-aligned transform, and complex clipping as `covered` or unsupported and hides the overlay, leaving the engine placeholder visible. Engine can compute coverage from a small hit-test grid plus stacking checks, or simpler, from "is any element above this one in paint order intersecting the rect". This is an approximation. Pages that rely on overlays above video (custom controls, modals) must not render broken video over them; hiding is the safe failure.
- navigation, tab close, stop, reload, and connection drop destroy players. After reconnect, tabs restore by URL only; playback does not resume and position is not kept. Audio stops as soon as the connection task tears down.
- shell crash or helper crash: helper is killed with the shell; if the helper dies, the engine element goes to `error` with a media error code, and the shell may respawn it on the next player.

## module boundaries

- engine (Blood, separate repo): `HTMLMediaElement` and controls, network byte source with `Range`, `Media` domain, layout/surface reporting, WebVTT, autoplay activation. No codec code.
- `src/cdp.rs`: parse `Media.*` events, emit media commands, route binary frames into the media channel, handle per-tab lifecycle hooks already present (`CloseTab`, `Navigate`, destroy, reconnect).
- new `src/media/` in the shell: `controller.rs` (player registry and policy), `helper.rs` (spawn, IPC framing, respawn), `overlay.rs` (texture upload, placement, caption drawing), `clock.rs` (snapshot smoothing for UI only; never the playback clock). Keep egui painting in `app.rs` like the existing overlays.
- `src/bin/bloodline-media.rs` or a workspace member: helper binary with demux, decode, audio, clock, IPC server. Prefer a separate binary target so shell compile time and dependency graph stay small; promote to a workspace crate only if codec deps slow `cargo test` too much.
- `tools/`: media fixture generator (dev-machine ffmpeg allowed), fixture pages, `media-check.mjs` driving a throwaway engine with the helper attached.

## milestones

Rough estimates assume one experienced developer familiar with Rust and Windows audio/video, and are dominated by engine work in Blood plus codec packaging. Treat as order-of-magnitude.

### M1: protocol and audio-only (WebM/Ogg Opus/Vorbis, WAV, FLAC)

Engine: `HTMLMediaElement` for audio, fetch through the page network stack, `Range` support, `Media` events/commands, binary stream path, clock reports. Shell: media controller, helper process, IPC, WASAPI output, state and tab audio indicator. No video surface yet.

- exit: fixture page plays a local Ogg and WebM audio file, `play`/`pause`/`seek`/`ended`/`duration`/`currentTime` behave, audio is audible, seek in a seekable file works, a non-seekable stream plays from start, paused tabs go silent on close and disconnect.
- effort: 3-5 weeks. Main risks: engine media element surface in Blood, binary frames over CDP websocket, helper IPC and audio device stability.

### M2: video playback and overlay

Engine: video layout, surface rect reporting, placeholder painting, engine-rendered controls, WebVTT cues, fullscreen through viewport. Shell: helper demux/decode, video frame path, egui overlay, placement and clipping, caption rendering, occlusion fallback. Codecs: VP8/VP9 in WebM with Opus/Vorbis first; add Media Foundation H.264/AAC/MP4 in the same or next step because most real video is H.264 MP4.

- exit: local WebM video plays with audible audio, lip sync holds within a perceptible tolerance over 10 minutes, pause/seek keep video and audio aligned, overlay tracks scroll and zoom, hidden when covered, controls work with mouse and keyboard, fullscreen works, closed tab frees audio and decode threads.
- effort: 5-8 weeks plus codec packaging time. Main risks: overlay occlusion accuracy, A/V sync under jitter, Media Foundation integration and hardware decode, C build toolchain for VP9/AV1.

### M3: performance and hardware decode

- move video frames to a shared GPU texture (D3D11 shared handle) if egui's renderer supports importing it; audit eframe backend first.
- hardware decode through Media Foundation/D3D11VA and, if worthwhile, VA-API on Linux hosts with audio routed elsewhere (likely out of scope for a Windows shell).
- adaptive buffering, underrun handling, frame drop policy, CPU and memory budgets, battery/background behavior, remote-host latency bounds over ssh tunnel.
- effort: 4-8 weeks. Risk: high, depends on renderer choice and codec backends.

### M4: streaming, MSE, and wider codec coverage

- `MediaSource`, `SourceBuffer`, `appendBuffer` and buffer ranges in engine JS, forwarded to helper; adaptive streaming via page JS players then becomes possible.
- AV1/rav1d, MP4 via Media Foundation, HLS/DASH only as far as page JS supports them over MSE.
- effort: 6-10 weeks. Risk: high, engine JS API surface and helper buffering complexity. This is where most real-world video sites live; without M4, compatibility is limited to direct-file pages.

### DRM / EME

Not planned. If ever required, it is a separate effort with a licensed CDM and protected output path, not an extension of this architecture. Until then, keep `requestMediaKeySystemAccess` rejecting clearly.

## test strategy

- fixture media generated at test time on a dev machine with ffmpeg (dev-only, not shipped): short WebM/VP8+Opus, WebM/VP9+Opus, Ogg/Opus, Ogg/Vorbis, WAV, FLAC, a long-audio file for seek and drift, a non-seekable stream endpoint, a truncated file, a file with wrong MIME, a multi-track WebVTT file. Keep fixtures small and regenerate with a script; do not commit large binaries.
- helper unit tests: demux probe, sample timestamp conversion, buffering policy, range mapping, clock drift correction using a fake audio clock and fake frame sink. Test seek math and end-of-stream without real devices.
- shell unit tests: `Media.*` JSON parsing, player registry lifecycle on tab close/navigation/reconnect, rect mapping through zoom, helper IPC framing, backpressure. Deterministic clock tests with injected time.
- engine integration: extend the node tooling (`tools/media-check.mjs`) against a throwaway engine with the helper running under a test mode that outputs "audio" to a WAV sink instead of a device. Assert element state transitions, `currentTime` monotonic and matching helper position within tolerance, seek accuracy, `ended` firing once, `error` on truncated/corrupt input, autoplay rejection without gesture and success after a synthesized click, range requests hitting the fixture server with correct headers.
- A/V sync measurement: fixture with a visual marker rendered at known timestamps and an audio click at the same timestamps. In test mode, record both schedules from the helper and shell and compute offset; also manual spot check with real audio hardware.
- overlay checks: fixture pages with video at various positions, zoom levels, object-fit modes, a modal over the video, a scrolling page, a transformed ancestor, and fullscreen. Assert overlay visibility decisions and placement stay within a pixel or two of expected rects.
- performance checks: dropped frames, audio underruns, CPU per 1080p30 VP9 and H.264 stream in helper and shell, memory ceiling. Use `tools/m0-probe.mjs` style measurements on the local WSL2 setup before trusting remote numbers.
- audio device testing cannot be fully automated. Cover device absent, device change, exclusive-mode conflict, and default-device switch by hand with a checklist and make sure failures surface as a clear page error, not silence.

## risks

- overlay compositing fidelity (z-order, transforms, clipping, rounded corners) is the largest visible-quality risk. Mitigation: conservative `covered` hiding and a placeholder painted by the engine; never show video floating over page UI that should cover it.
- engine scope: Blood engine changes (media element, binary frames, range fetch, layout reporting) are outside this repo and may be the schedule bottleneck. Prototype the protocol with a stub engine mode before depending on real engine support.
- codec packaging and licensing: C toolchain and legal review for VP9/AV1/Opus; H.264/AAC only through the OS. Do not let a convenience decoder drag FFmpeg into the distributed binary.
- A/V sync over remote ssh tunnels: audio is host-local, but media bytes originate on the engine host. Large buffers are acceptable for playback; seek latency will be worse than local. Do not promise gapless remote playback until measured.
- helper stability: codec bugs crash processes. Isolation is the mitigation; respawn and surface errors.
- effort is large for one developer. M1+M2 is the realistic first ship; M4 is a separate project and should not be promised in the same release.

## limits and open questions

- engine binary frames: does the Blood websocket server support binary messages in both directions? If not, add a second media websocket or framed JSON transport before M1.
- eframe renderer backend: wgpu or glow in the current build? This decides whether shared GPU textures for zero-copy video are feasible in M3.
- demux ownership for MP4/H.264: use Media Foundation source reader (demux and decode together, Windows only) or a Rust demuxer feeding Media Foundation decoders. Pick during M2.
- how engine computes `covered` cheaply and correctly, and whether CSS transforms can be passed through for a better approximation than hide or axis-aligned overlay.
- background tab policy: audio continues, video pauses. Confirm battery and CPU behavior on laptops.
- whether media controls should ever be shell-rendered (for audio elements there is no surface; engine controls inside the page are still needed). Current answer: engine only.
- MSE timing and memory: appended ranges can be large and out of order; decide how much buffering the helper and engine keep before M4.
- reconnect/restore losing playback position: acceptable now, but users may expect position restore. If wanted, store last position per tab URL in shell and seek after reconnect, page permitting.
- legal sign-off on AV1 (Sisvel pool), VP9, and Opus before bundling decoders, and on Media Foundation usage terms.
- no plan for screen capture, `<canvas>` video effects (frame extraction from video into canvas), or WebRTC. Those need a frame access path that is out of scope here.

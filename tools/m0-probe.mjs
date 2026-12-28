// M0 probe: measure Page.startScreencast and Input.* against a real engine.
// usage: node tools/m0-probe.mjs [path-to-blood-browser]

import { spawn } from 'node:child_process';
import http from 'node:http';
import { createHash } from 'node:crypto';
import { rmSync } from 'node:fs';

const BIN = process.argv[2] || 'blood-browser';
const CDP_PORT = Number(process.env.PROBE_PORT || 9333);
const PROFILE = process.env.PROBE_PROFILE || '/tmp/bloodline-probe-profile';
const VIEW_W = 1280;
const VIEW_H = 800;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const pct = (arr, p) => {
  if (!arr.length) return null;
  const s = [...arr].sort((a, b) => a - b);
  return Number(s[Math.min(s.length - 1, Math.floor((p / 100) * s.length))].toFixed(1));
};
const round = (n, d = 1) => Number(n.toFixed(d));

function makePage(port) {
  const paragraphs = Array.from({ length: 200 }, (_, i) =>
    `<p>paragraph ${i + 1}. the quick brown fox jumps over the lazy dog while eight wizards quickly vex a grumpy sphinx of black quartz. ${'lorem ipsum dolor sit amet '.repeat(4)}</p>`).join('\n');
  const html = `<!doctype html><html><head><meta charset="utf-8"><title>m0 probe</title>
<style>body{margin:0;font:16px/1.5 sans-serif;background:#fff;color:#111} p{padding:8px 24px;margin:0}
#btn{display:block;font-size:20px;margin:24px;padding:12px 24px} #q{display:block;font-size:20px;margin:24px;padding:8px;width:320px}</style></head>
<body><input id="q" placeholder="type here"><button id="btn" onclick="document.body.style.background='#1478dc';this.textContent='clicked'">press</button>
${paragraphs}</body></html>`;
  const server = http.createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    res.end(html);
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server)));
}

class Cdp {
  constructor(url) {
    this.url = url;
    this.nextId = 1;
    this.pending = new Map();
    this.listeners = new Map();
  }
  open() {
    this.ws = new WebSocket(this.url);
    this.ws.onmessage = (ev) => this.onMessage(JSON.parse(ev.data));
    this.ws.onclose = () => {
      for (const p of this.pending.values()) p.reject(new Error('websocket closed'));
      this.pending.clear();
    };
    return new Promise((resolve, reject) => {
      this.ws.onopen = () => resolve();
      this.ws.onerror = () => reject(new Error('websocket failed to open'));
    });
  }
  onMessage(msg) {
    if (msg.id !== undefined) {
      const p = this.pending.get(msg.id);
      if (!p) return;
      this.pending.delete(msg.id);
      if (msg.error) p.reject(new Error(msg.error.message || 'cdp error'));
      else p.resolve(msg.result || {});
      return;
    }
    const list = this.listeners.get(msg.method);
    if (list) for (const f of [...list]) f(msg.params || {}, msg.sessionId);
  }
  send(method, params = {}, sessionId) {
    const id = this.nextId++;
    const msg = { id, method, params };
    if (sessionId) msg.sessionId = sessionId;
    this.ws.send(JSON.stringify(msg));
    return new Promise((resolve, reject) => this.pending.set(id, { resolve, reject }));
  }
  on(method, f) {
    if (!this.listeners.has(method)) this.listeners.set(method, []);
    this.listeners.get(method).push(f);
  }
  close() {
    try { this.ws.close(); } catch {}
  }
}

async function waitForVersion(port, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  let last = 'no answer';
  while (Date.now() < deadline) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (r.ok) return await r.json();
      last = `status ${r.status}`;
    } catch (e) {
      last = String(e);
    }
    await sleep(100);
  }
  throw new Error(`engine did not answer on 127.0.0.1:${port}: ${last}`);
}

const frames = [];
const frameWaiters = [];
function onFrame(f) {
  frames.push(f);
  for (const w of [...frameWaiters]) {
    if (w.pred(f)) {
      frameWaiters.splice(frameWaiters.indexOf(w), 1);
      w.resolve(f);
    }
  }
}
function waitFrame(pred, timeoutMs = 4000) {
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      const i = frameWaiters.findIndex((w) => w.resolve === done);
      if (i >= 0) frameWaiters.splice(i, 1);
      resolve(null);
    }, timeoutMs);
    const done = (f) => { clearTimeout(timer); resolve(f); };
    frameWaiters.push({ pred, resolve: done });
  });
}

let engine;
let server;
let cdp;
try {
  server = await makePage();
  const pageUrl = `http://127.0.0.1:${server.address().port}/`;
  rmSync(PROFILE, { recursive: true, force: true });
  engine = spawn(BIN, ['serve', '--cdp', '--port', String(CDP_PORT), '--process-per-page', '--user-data-dir', PROFILE], { stdio: ['ignore', 'ignore', 'inherit'] });
  const version = await waitForVersion(CDP_PORT);

  cdp = new Cdp(version.webSocketDebuggerUrl);
  await cdp.open();
  const rev = await cdp.send('Browser.getVersion');
  await cdp.send('Target.setDiscoverTargets', { discover: true });
  let opener = null;
  cdp.on('Target.targetCreated', (p) => {
    if (p.targetInfo.type === 'page' && !opener) opener = p.targetInfo.openerId ?? '';
  });
  const created = await cdp.send('Target.createTarget', { url: pageUrl });
  const attached = await cdp.send('Target.attachToTarget', { targetId: created.targetId, flatten: true });
  const sid = attached.sessionId;
  await cdp.send('Page.enable', {}, sid);
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: VIEW_W, height: VIEW_H, deviceScaleFactor: 1, mobile: false }, sid);

  cdp.on('Page.screencastFrame', (p, eventSid) => {
    const t = performance.now();
    const hash = createHash('sha1').update(p.data).digest('hex').slice(0, 12);
    const f = {
      t,
      b64_bytes: p.data.length,
      hash,
      w: p.metadata.deviceWidth,
      h: p.metadata.deviceHeight,
      scroll_y: p.metadata.scrollOffsetY,
    };
    cdp.send('Page.screencastFrameAck', { sessionId: p.sessionId }, eventSid).catch(() => {});
    onFrame(f);
  });

  // wait for the document to finish loading, then measure reality
  await sleep(1500);
  const evaluate = async (expression) => {
    const r = await cdp.send('Runtime.evaluate', { expression, returnByValue: true }, sid);
    if (r.exceptionDetails) throw new Error(`page exception: ${r.exceptionDetails.text}`);
    return r.result?.value;
  };
  const doc = await evaluate('({title: document.title, url: location.href, height: document.documentElement.scrollHeight})');

  await cdp.send('Page.startScreencast', { format: 'jpeg', quality: 80, everyNthFrame: 1, maxFramesInFlight: 2 }, sid);
  const first = await waitFrame(() => true);
  const result = { engine: rev.revision, doc, viewport: [VIEW_W, VIEW_H] };
  if (!first) throw new Error('no first screencast frame within 4s');

  // idle: how many frames arrive with no input
  const idleStart = performance.now();
  frames.length = 0;
  await sleep(2000);
  const idleFrames = frames.filter((f) => f.t >= idleStart);
  result.idle = { frames_in_2s: idleFrames.length };

  // scroll: 12 wheel steps 50ms apart
  frames.length = 0;
  const wheelDispatches = [];
  for (let i = 0; i < 12; i++) {
    wheelDispatches.push(performance.now());
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: 640, y: 500, deltaX: 0, deltaY: 240, modifiers: 0 }, sid);
    await sleep(50);
  }
  await sleep(400);
  const scrollFrames = [...frames];
  const scrollLatency = wheelDispatches.map((t0) => {
    const f = scrollFrames.find((x) => x.t >= t0);
    return f ? round(f.t - t0) : null;
  }).filter((x) => x !== null);
  const scrollSpan = scrollFrames.length ? scrollFrames[scrollFrames.length - 1].t - wheelDispatches[0] : 0;
  const sizes = scrollFrames.map((f) => f.b64_bytes);
  result.scroll = {
    wheel_events: 12,
    frames: scrollFrames.length,
    fps_during_scroll: scrollSpan > 0 ? round((scrollFrames.length / scrollSpan) * 1000) : null,
    input_to_frame_ms: scrollLatency,
    p50_ms: pct(scrollLatency, 50),
    p95_ms: pct(scrollLatency, 95),
    frame_kb_p50: pct(sizes.map((s) => s * 0.75 / 1024), 50),
    frame_kb_max: sizes.length ? round(Math.max(...sizes) * 0.75 / 1024) : null,
    scroll_y_last: scrollFrames.at(-1)?.scroll_y,
  };

  // scroll back to the top so the controls are inside the viewport
  await evaluate('window.scrollTo(0, 0)');
  await sleep(300);
  frames.length = 0;

  // click: button changes body background and its own text
  const box = await evaluate("(() => { const r = document.getElementById('btn').getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()");
  const beforeClick = frames.at(-1)?.hash ?? null;
  const clickWait = waitFrame((f) => f.hash !== beforeClick, 4000);
  const clickT0 = performance.now();
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: box.x, y: box.y, button: 'none', buttons: 0 }, sid);
  await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: box.x, y: box.y, button: 'left', buttons: 1, clickCount: 1 }, sid);
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: box.x, y: box.y, button: 'left', buttons: 0, clickCount: 1 }, sid);
  const clickFrame = await clickWait;
  const clickState = await evaluate("document.getElementById('btn').textContent + '|' + getComputedStyle(document.body).backgroundColor");
  result.click = { changed: clickState, input_to_frame_ms: clickFrame ? round(clickFrame.t - clickT0) : null };

  // type into the input
  const qbox = await evaluate("(() => { const r = document.getElementById('q').getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()");
  await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: qbox.x, y: qbox.y, button: 'left', buttons: 1, clickCount: 1 }, sid);
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: qbox.x, y: qbox.y, button: 'left', buttons: 0, clickCount: 1 }, sid);
  await sleep(150);
  await evaluate("document.getElementById('q').value = ''");
  const beforeType = frames.at(-1)?.hash ?? null;
  const typeWait = waitFrame((f) => f.hash !== beforeType, 4000);
  const typeT0 = performance.now();
  await cdp.send('Input.insertText', { text: 'hello world' }, sid);
  const typeFrame = await typeWait;
  const typed = await evaluate("document.getElementById('q').value");
  result.type = { value: typed, input_to_frame_ms: typeFrame ? round(typeFrame.t - typeT0) : null };

  // keyboard: Enter with text, then Backspace via rawKeyDown
  const keyT0 = performance.now();
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r', modifiers: 0 }, sid);
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, modifiers: 0 }, sid);
  const afterEnter = await evaluate("JSON.stringify(document.getElementById('q').value)");
  await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8, modifiers: 0 }, sid);
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8, modifiers: 0 }, sid);
  const afterBackspace = await evaluate("JSON.stringify(document.getElementById('q').value)");
  result.keys = { after_enter: afterEnter, after_backspace: afterBackspace, roundtrip_ms: round(performance.now() - keyT0) };

  // direct screenshot cost for comparison
  const shotTimes = [];
  for (let i = 0; i < 5; i++) {
    const t0 = performance.now();
    await cdp.send('Page.captureScreenshot', { format: 'jpeg', quality: 80 }, sid);
    shotTimes.push(round(performance.now() - t0));
  }
  result.capture_screenshot_ms = shotTimes;

  // navigation + history
  await cdp.send('Page.navigate', { url: pageUrl + '?next=1' }, sid);
  await sleep(700);
  const hist = await cdp.send('Page.getNavigationHistory', {}, sid);
  result.history = { index: hist.currentIndex, entries: hist.entries.map((e) => e.url.replace(pageUrl, '/')) };
  result.navigated_url = await evaluate('location.search');

  console.log(JSON.stringify(result, null, 2));
} catch (err) {
  console.error('probe failed:', err);
  process.exitCode = 1;
} finally {
  try { if (cdp) { await cdp.send('Browser.close').catch(() => {}); cdp.close(); } } catch {}
  await sleep(300);
  try { engine?.kill(); } catch {}
  try { server?.close(); } catch {}
}

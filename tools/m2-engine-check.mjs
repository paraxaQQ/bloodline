// M2 engine checks: popups, downloads, find/selection via Runtime.evaluate.
// usage: node tools/m2-engine-check.mjs [host:port] [engine-side download dir]

const HOST_PORT = process.argv[2] || '127.0.0.1:9222';
const DL_PATH = process.argv[3] || '/root/bloodline-probe/downloads';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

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

const findScript = (query, direction) => `(() => {
  const q = ${JSON.stringify(query)};
  const st = window.__blf || (window.__blf = { q: null, ranges: [], i: -1 });
  if (st.q !== q) {
    st.q = q; st.ranges = []; st.i = -1;
    if (q) {
      const lower = q.toLowerCase();
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, null);
      let n;
      while ((n = walker.nextNode())) {
        const text = n.nodeValue.toLowerCase();
        let from = 0;
        while (true) {
          const at = text.indexOf(lower, from);
          if (at < 0) break;
          const r = document.createRange();
          r.setStart(n, at); r.setEnd(n, at + q.length);
          st.ranges.push(r);
          from = at + Math.max(1, q.length);
        }
      }
    }
  }
  if (!st.ranges.length) return '0 0';
  if (st.i < 0) st.i = ${direction} > 0 ? 0 : st.ranges.length - 1;
  else st.i = (st.i + ${direction} + st.ranges.length) % st.ranges.length;
  const r = st.ranges[st.i];
  const sel = window.getSelection();
  sel.removeAllRanges();
  sel.addRange(r);
  const el = r.startContainer.parentElement || r.startContainer;
  if (el && el.scrollIntoView) el.scrollIntoView({ block: 'center' });
  return (st.i + 1) + ' ' + st.ranges.length;
})()`;

let cdp;
const ownTargets = [];
try {
  const version = await (await fetch(`http://${HOST_PORT}/json/version`)).json();
  cdp = new Cdp(version.webSocketDebuggerUrl);
  await cdp.open();
  const rev = await cdp.send('Browser.getVersion');

  const targets = [];
  const downloads = [];
  cdp.on('Target.targetCreated', (p) => targets.push({ kind: 'created', ...p.targetInfo }));
  cdp.on('Target.targetDestroyed', (p) => targets.push({ kind: 'destroyed', targetId: p.targetId }));
  cdp.on('Browser.downloadWillBegin', (p) => downloads.push({ event: 'willBegin', ...p }));
  cdp.on('Browser.downloadProgress', (p) => downloads.push({ event: 'progress', ...p }));

  await cdp.send('Target.setDiscoverTargets', { discover: true });
  const created = await cdp.send('Target.createTarget', { url: 'about:blank' });
  const pageTarget = created.targetId;
  ownTargets.push(pageTarget);
  const attached = await cdp.send('Target.attachToTarget', { targetId: pageTarget, flatten: true });
  const sid = attached.sessionId;
  await cdp.send('Page.enable', {}, sid);
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1000, height: 700, deviceScaleFactor: 1, mobile: false }, sid);
  const evaluate = async (expression, session = sid) => {
    const r = await cdp.send('Runtime.evaluate', { expression, returnByValue: true }, session);
    if (r.exceptionDetails) throw new Error('page exception: ' + r.exceptionDetails.text);
    return r.result?.value;
  };
  const clickElement = async (selector) => {
    const box = await evaluate(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: box.x, y: box.y, button: 'none', buttons: 0 }, sid);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: box.x, y: box.y, button: 'left', buttons: 1, clickCount: 1 }, sid);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: box.x, y: box.y, button: 'left', buttons: 0, clickCount: 1 }, sid);
    return box;
  };

  const out = { engine: rev.revision };

  // 1. popup opened by a target=_blank link
  await cdp.send('Page.setDocumentContent', { frameId: (await cdp.send('Page.getFrameTree', {}, sid)).frameTree.frame.id, html: '<title>main</title><a id="lnk" target="_blank" href="data:text/html,<title>popup</title><h1>popup body</h1>">open popup</a>' }, sid);
  targets.length = 0;
  await clickElement('#lnk');
  await sleep(1500);
  const popupCreated = targets.find((t) => t.kind === 'created' && t.openerId === pageTarget);
  if (popupCreated) ownTargets.push(popupCreated.targetId);
  out.popup = {
    created_with_opener: Boolean(popupCreated),
    url: popupCreated?.url,
    title: popupCreated?.title,
    events: targets.map((t) => `${t.kind}:${t.type}:opener=${t.openerId || ''}`),
  };
  if (popupCreated) {
    try {
      const patt = await cdp.send('Target.attachToTarget', { targetId: popupCreated.targetId, flatten: true });
      await sleep(300);
      out.popup.text = await evaluate('document.body.textContent', patt.sessionId);
    } catch (e) {
      out.popup.attach_error = String(e.message || e);
    }
  }

  // 2. download: data url link with download attribute
  const rules = await cdp.send('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: DL_PATH, eventsEnabled: true });
  await cdp.send('Page.setDocumentContent', { frameId: (await cdp.send('Page.getFrameTree', {}, sid)).frameTree.frame.id, html: '<title>dl</title><a id="d" download="probe.txt" href="data:text/plain;charset=utf-8,hello%20bloodline">download me</a>' }, sid);
  downloads.length = 0;
  await clickElement('#d');
  await sleep(2000);
  out.download = {
    setRules: rules,
    events: downloads,
    pageUrlAfter: await evaluate('location.href'),
  };

  // 3. find in page with ranges + selection + scrollIntoView
  const paragraphs = Array.from({ length: 60 }, (_, i) =>
    `<p>${i === 5 ? 'start needle here.' : ''} paragraph ${i}. ${'filler words to push the next match far down the document. '.repeat(4)}${i % 9 === 0 ? 'another needle sits here.' : ''}${i === 56 ? ' last needle near the bottom.' : ''}</p>`).join('');
  await cdp.send('Page.setDocumentContent', { frameId: (await cdp.send('Page.getFrameTree', {}, sid)).frameTree.frame.id, html: `<title>find</title><style>p{margin:0;padding:12px;font:16px/1.5 sans-serif}</style>${paragraphs}` }, sid);
  const before = await evaluate('String(window.scrollY)');
  const step1 = await evaluate(findScript('needle', 1));
  const sel1 = await evaluate('String(window.getSelection())');
  const scroll1 = await evaluate('String(window.scrollY)');
  const step2 = await evaluate(findScript('needle', 1));
  const scroll2 = await evaluate('String(window.scrollY)');
  const stepPrev = await evaluate(findScript('needle', -1));
  const missing = await evaluate(findScript('zzzznotfound', 1));
  out.find = {
    there: await evaluate('String(typeof window.getSelection)'),
    before, step1, sel1, scroll1, step2, scroll2, stepPrev, missing,
  };

  console.log(JSON.stringify(out, null, 2));
} catch (err) {
  console.error('check failed:', err);
  process.exitCode = 1;
} finally {
  if (cdp) {
    for (const targetId of ownTargets.reverse()) {
      try { await cdp.send('Target.closeTarget', { targetId }); } catch {}
    }
    cdp.close();
  }
}

// Engine-level browsing matrix over raw CDP against the local fixture site.
// usage: node tools/browse-check.mjs [host:port] [fixture-base-url]

import fs from 'node:fs';

const HOST_PORT = process.argv[2] || '127.0.0.1:9222';
const FIXTURE = (process.argv[3] || 'http://127.0.0.1:8765').replace(/\/$/, '');
const DOWNLOAD_DIR = '/tmp/bl-check-downloads';
const DOWNLOAD_FILE = `${DOWNLOAD_DIR}/fixture.txt`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

class Cdp {
  constructor(url, timeoutMs = 5000) {
    this.url = url;
    this.timeoutMs = timeoutMs;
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
  send(method, params = {}, sessionId, timeoutMs = this.timeoutMs) {
    const id = this.nextId++;
    const msg = { id, method, params };
    if (sessionId) msg.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.pending.has(id)) {
          this.pending.delete(id);
          reject(new Error(`cdp timeout after ${timeoutMs}ms: ${method}`));
        }
      }, timeoutMs);
      timer.unref?.();
      this.pending.set(id, {
        resolve: (v) => { clearTimeout(timer); resolve(v); },
        reject: (e) => { clearTimeout(timer); reject(e); },
      });
      try {
        this.ws.send(JSON.stringify(msg));
      } catch (e) {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(e);
      }
    });
  }
  on(method, f) {
    if (!this.listeners.has(method)) this.listeners.set(method, []);
    this.listeners.get(method).push(f);
  }
  close() {
    try { this.ws.close(); } catch {}
  }
}

function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

function fail(detail) {
  const err = new Error(typeof detail === 'string' ? detail : JSON.stringify(detail));
  err.detail = detail;
  throw err;
}

async function waitFor(fn, timeoutMs = 5000, intervalMs = 50) {
  const start = Date.now();
  let lastErr;
  while (true) {
    try {
      const v = await fn();
      if (v) return v;
    } catch (e) {
      lastErr = e;
    }
    if (Date.now() - start >= timeoutMs) {
      throw new Error(`timed out after ${timeoutMs}ms${lastErr ? ` (last error: ${lastErr.message})` : ''}`);
    }
    await sleep(intervalMs);
  }
}

const urlFor = (p) => (/^https?:\/\//.test(p) ? p : FIXTURE + p);

let cdp;
let sid;
let pageTarget;
const ownTargets = new Set();
const results = [];
let engineLabel = null;

const targetCreated = [];
const targetDestroyed = [];
const targetInfoChanged = [];
const dialogOpening = [];
const dialogClosed = [];
const downloadEvents = [];
let loadEvents = 0;
let observedDialogClosed = [];

async function evaluate(expression, session = sid) {
  const r = await cdp.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }, session);
  if (r.exceptionDetails) {
    const desc = r.exceptionDetails.exception?.description || r.exceptionDetails.text || 'exception';
    throw new Error('page exception: ' + desc);
  }
  return r.result?.value;
}

async function goto(pathOrUrl, { timeout = 6000, finalPath = null } = {}) {
  const url = urlFor(pathOrUrl);
  const wantPath = finalPath || new URL(url).pathname;
  const before = loadEvents;
  const res = await cdp.send('Page.navigate', { url }, sid, Math.max(5000, timeout));
  if (res.errorText) throw new Error(`navigate ${url} failed: ${res.errorText}`);
  await waitFor(async () => {
    if (loadEvents <= before) return false;
    const st = await evaluate('({ ready: document.readyState, path: location.pathname })');
    return st && st.ready === 'complete' && st.path === wantPath;
  }, timeout);
  return res;
}

async function elementBox(selector) {
  return await evaluate(`(() => {
    const el = document.querySelector(${JSON.stringify(selector)});
    if (!el) throw new Error('missing element ' + ${JSON.stringify(selector)});
    el.scrollIntoView({ block: 'center', inline: 'center' });
    const r = el.getBoundingClientRect();
    return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
  })()`);
}

async function clickElement(selector) {
  const box = await elementBox(selector);
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: box.x, y: box.y, button: 'none', buttons: 0 }, sid);
  await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: box.x, y: box.y, button: 'left', buttons: 1, clickCount: 1 }, sid);
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: box.x, y: box.y, button: 'left', buttons: 0, clickCount: 1 }, sid);
  return box;
}

// Responses to these can be withheld by the engine until the JS dialog is handled.
function fireClickNoAwait(box) {
  const calls = [
    ['mouseMoved', { button: 'none', buttons: 0 }],
    ['mousePressed', { button: 'left', buttons: 1, clickCount: 1 }],
    ['mouseReleased', { button: 'left', buttons: 0, clickCount: 1 }],
  ];
  return calls.map(([type, extra]) => {
    const p = cdp.send('Input.dispatchMouseEvent', { type, x: box.x, y: box.y, ...extra }, sid, 10000);
    p.catch(() => {});
    return p;
  });
}

async function runCheck(name, fn) {
  try {
    const detail = await fn();
    results.push({ name, ok: true, detail });
  } catch (e) {
    try { await cdp.send('Page.handleJavaScriptDialog', { accept: false }, sid, 1500); } catch {}
    results.push({ name, ok: false, detail: e?.detail ?? String(e?.message || e) });
  }
}

async function main() {
  const version = await (await fetch(`http://${HOST_PORT}/json/version`, { signal: AbortSignal.timeout(5000) })).json();
  cdp = new Cdp(version.webSocketDebuggerUrl);
  await cdp.open();
  const rev = await cdp.send('Browser.getVersion');
  engineLabel = `${rev.product} r${rev.revision}`;

  cdp.on('Page.loadEventFired', () => { loadEvents++; });
  cdp.on('Page.javascriptDialogOpening', (p, session) => dialogOpening.push({ ...p, sessionId: session, at: Date.now() }));
  cdp.on('Page.javascriptDialogClosed', (p, session) => dialogClosed.push({ ...p, sessionId: session, at: Date.now() }));
  cdp.on('Target.targetCreated', (p) => targetCreated.push({ at: Date.now(), targetInfo: p.targetInfo || {} }));
  cdp.on('Target.targetDestroyed', (p) => targetDestroyed.push({ at: Date.now(), targetId: p.targetId }));
  cdp.on('Target.targetInfoChanged', (p) => targetInfoChanged.push({ at: Date.now(), targetInfo: p.targetInfo || {} }));
  cdp.on('Browser.downloadWillBegin', (p) => downloadEvents.push({ event: 'willBegin', ...p }));
  cdp.on('Browser.downloadProgress', (p) => downloadEvents.push({ event: 'progress', ...p }));

  await cdp.send('Target.setDiscoverTargets', { discover: true });
  const created = await cdp.send('Target.createTarget', { url: 'about:blank' });
  pageTarget = created.targetId;
  ownTargets.add(pageTarget);
  const attached = await cdp.send('Target.attachToTarget', { targetId: pageTarget, flatten: true });
  sid = attached.sessionId;
  await cdp.send('Page.enable', {}, sid);
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1000, height: 700, deviceScaleFactor: 1, mobile: false }, sid);

  await runCheck('static', async () => {
    await goto('/static');
    const title = await waitFor(async () => {
      const t = await evaluate('document.title');
      return t === 'Static fixture' ? t : false;
    }, 3000);
    const h1 = await evaluate(`(document.querySelector('h1')?.textContent || '').trim()`);
    assert(h1 === 'Static fixture page', `h1 was ${JSON.stringify(h1)}`);
    await goto('/static2');
    const title2 = await waitFor(async () => {
      const t = await evaluate('document.title');
      return t === 'Static two' ? t : false;
    }, 3000);
    return { staticTitle: title, h1, static2Title: title2 };
  });

  await runCheck('redirect', async () => {
    await goto('/redirect', { finalPath: '/static' });
    const info = await waitFor(async () => {
      const st = await evaluate('({ href: location.href, title: document.title, ready: document.readyState })');
      return st.ready === 'complete' && st.href === `${FIXTURE}/static?from=redirect` && st.title === 'Static fixture' ? st : false;
    }, 3000);
    return info;
  });

  await runCheck('history', async () => {
    await goto('/static');
    await goto('/static2');
    await goto('/app');
    const hist = await cdp.send('Page.getNavigationHistory', {}, sid);
    const entries = hist.entries || [];
    const ids = entries.map((e) => e.id);
    const expectedIds = entries.map((_, i) => i);
    assert(JSON.stringify(ids) === JSON.stringify(expectedIds), `entry ids ${JSON.stringify(ids)} expected ${JSON.stringify(expectedIds)}`);
    assert(hist.currentIndex === entries.length - 1, `currentIndex ${hist.currentIndex} expected ${entries.length - 1}`);
    const prev = entries[hist.currentIndex - 1];
    assert(prev && new URL(prev.url).pathname === '/static2', `entry before current is ${JSON.stringify(prev?.url)}`);
    await cdp.send('Page.navigateToHistoryEntry', { entryId: prev.id }, sid);
    await waitFor(async () => {
      const st = await evaluate('({ path: location.pathname, ready: document.readyState, title: document.title })');
      return st.path === '/static2' && st.ready === 'complete' && st.title === 'Static two' ? st : false;
    }, 3000);
    const hist2 = await cdp.send('Page.getNavigationHistory', {}, sid);
    const next = hist2.entries[hist2.currentIndex + 1];
    assert(next && new URL(next.url).pathname === '/app', `entry after current is ${JSON.stringify(next?.url)} (currentIndex ${hist2.currentIndex})`);
    await cdp.send('Page.navigateToHistoryEntry', { entryId: next.id }, sid);
    const fwd = await waitFor(async () => {
      const st = await evaluate('({ href: location.href, path: location.pathname, ready: document.readyState })');
      return st.path === '/app' && st.ready === 'complete' ? st : false;
    }, 3000);
    return {
      entries: entries.map((e) => ({ id: e.id, url: e.url })),
      currentIndexBefore: hist.currentIndex,
      currentIndexAfterBack: hist2.currentIndex,
      backUrl: prev.url,
      forwardUrl: fwd.href,
    };
  });

  await runCheck('js_input', async () => {
    await goto('/app');
    await waitFor(async () => (await evaluate('document.querySelector("#name") !== null')), 2000);
    await clickElement('#name');
    const focused = await evaluate('document.activeElement && document.activeElement.id');
    assert(focused === 'name', `#name not focused, activeElement=${JSON.stringify(focused)}`);
    await cdp.send('Input.insertText', { text: 'hello' }, sid);
    const mirror1 = await waitFor(async () => {
      const t = await evaluate('document.querySelector("#mirror").textContent');
      return t === 'hello' ? t : false;
    }, 1500);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8, nativeVirtualKeyCode: 8 }, sid);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8, nativeVirtualKeyCode: 8 }, sid);
    const mirror2 = await waitFor(async () => {
      const t = await evaluate('document.querySelector("#mirror").textContent');
      return t === 'hell' ? t : false;
    }, 1500);
    await clickElement('#add');
    const added = await waitFor(async () => {
      const st = await evaluate('({ count: document.querySelector("#count").textContent, items: Array.from(document.querySelectorAll("#items li")).map((li) => li.textContent) })');
      return st.count === '1' && st.items.includes('hell') ? st : false;
    }, 1500);
    const infoStart = targetInfoChanged.length;
    const clickAt = Date.now();
    await clickElement('#tab-two');
    const tab = await waitFor(async () => {
      const st = await evaluate('({ hash: location.hash, view: document.querySelector("#tabview").textContent, title: document.title })');
      return st.hash === '#two' && st.view === '#two' ? st : false;
    }, 1500);
    let titleEvent = null;
    try {
      titleEvent = await waitFor(() => {
        const e = targetInfoChanged.slice(infoStart).find((x) => x.targetInfo.targetId === pageTarget && x.targetInfo.title === 'JS app #two');
        return e ? { title: e.targetInfo.title, url: e.targetInfo.url, latencyMs: e.at - clickAt } : false;
      }, 1500);
    } catch {}
    assert(titleEvent, `no Target.targetInfoChanged with title "JS app #two" within 1.5s; events: ${JSON.stringify(targetInfoChanged.slice(infoStart).map((x) => ({ title: x.targetInfo.title, url: x.targetInfo.url })))}`);
    return {
      mirrorAfterInsert: mirror1,
      mirrorAfterBackspace: mirror2,
      count: added.count,
      items: added.items,
      hash: tab.hash,
      tabview: tab.view,
      title: tab.title,
      titleEvent,
    };
  });

  await runCheck('form_get', async () => {
    await goto('/form');
    await clickElement('#q');
    await cdp.send('Input.insertText', { text: 'alpha beta' }, sid);
    await clickElement('#note');
    await cdp.send('Input.insertText', { text: 'line one' }, sid);
    const set = await evaluate(`(() => {
      const color = document.querySelector('#color');
      color.value = 'green';
      const agree = document.querySelector('#agree');
      agree.checked = true;
      return { color: color.value, agree: agree.checked };
    })()`);
    assert(set.color === 'green' && set.agree === true, `setting controls returned ${JSON.stringify(set)}`);
    await clickElement('#send');
    await waitFor(async () => {
      const st = await evaluate('({ path: location.pathname, ready: document.readyState, hasOut: !!document.querySelector("#out") })');
      return st.path === '/echo' && st.ready === 'complete' && st.hasOut ? st : false;
    }, 4000);
    const data = await evaluate('JSON.parse(document.querySelector("#out").textContent)');
    assert(data.method === 'GET', `method ${JSON.stringify(data.method)}`);
    assert(data.query?.q === 'alpha beta', `query.q ${JSON.stringify(data.query?.q)}`);
    assert(data.query?.note === 'line one', `query.note ${JSON.stringify(data.query?.note)}`);
    assert(data.query?.color === 'green', `query.color ${JSON.stringify(data.query?.color)}`);
    assert(data.query?.agree === 'yes', `query.agree ${JSON.stringify(data.query?.agree)}`);
    return { url: await evaluate('location.href'), data };
  });

  await runCheck('form_post', async () => {
    await goto('/form');
    await clickElement('#ptext');
    await cdp.send('Input.insertText', { text: 'posted text' }, sid);
    await clickElement('#postsend');
    await waitFor(async () => {
      const st = await evaluate('({ path: location.pathname, ready: document.readyState, hasOut: !!document.querySelector("#out") })');
      return st.path === '/echo' && st.ready === 'complete' && st.hasOut ? st : false;
    }, 4000);
    const data = await evaluate('JSON.parse(document.querySelector("#out").textContent)');
    const parsed = Object.fromEntries(new URLSearchParams(data.body || ''));
    assert(data.method === 'POST', `method ${JSON.stringify(data.method)}`);
    assert(parsed.ptext === 'posted text', `decoded ptext ${JSON.stringify(parsed.ptext)} from body ${JSON.stringify(data.body)}`);
    return { url: await evaluate('location.href'), method: data.method, body: data.body, parsed };
  });

  await runCheck('dialogs', async () => {
    await goto('/dialog');
    const cases = [
      { id: 'alert', type: 'alert', message: 'hello from alert', expected: 'alert returned', accept: true },
      { id: 'confirm', type: 'confirm', message: 'are you sure?', expected: 'confirm returned false', accept: false },
      { id: 'prompt', type: 'prompt', message: 'type something', defaultPrompt: 'default', expected: 'prompt returned "typed answer"', accept: true, promptText: 'typed answer' },
    ];
    const detail = [];
    const pending = [];
    let prevText = await evaluate('document.querySelector("#result").textContent');
    observedDialogClosed = [];
    for (const c of cases) {
      const openStart = dialogOpening.length;
      const closedStart = dialogClosed.length;
      const box = await elementBox('#' + c.id);
      pending.push(...fireClickNoAwait(box));
      let opened;
      try {
        opened = await waitFor(() => dialogOpening.slice(openStart).find((e) => e.sessionId === sid), 1500);
      } catch (e) {
        throw new Error(`${c.id}: no Page.javascriptDialogOpening: ${e.message}`);
      }
      const openedInfo = { type: opened.type, message: opened.message, defaultPrompt: opened.defaultPrompt, url: opened.url };
      assert(opened.type === c.type, `${c.id}: dialog type ${JSON.stringify(opened.type)}, expected ${JSON.stringify(c.type)}`);
      assert(opened.message === c.message, `${c.id}: dialog message ${JSON.stringify(opened.message)}, expected ${JSON.stringify(c.message)}`);
      if (c.defaultPrompt !== undefined) {
        assert(opened.defaultPrompt === c.defaultPrompt, `${c.id}: defaultPrompt ${JSON.stringify(opened.defaultPrompt)}, expected ${JSON.stringify(c.defaultPrompt)}`);
      }
      const params = { accept: c.accept };
      if (c.promptText !== undefined) params.promptText = c.promptText;
      await cdp.send('Page.handleJavaScriptDialog', params, sid);
      let text = prevText;
      try {
        await waitFor(async () => {
          text = await evaluate('document.querySelector("#result").textContent');
          return text !== prevText;
        }, 2000);
      } catch {}
      let closed = null;
      try {
        const ev = await waitFor(() => dialogClosed.slice(closedStart).find((e) => e.sessionId === sid), 800);
        closed = { result: ev.result, userInput: ev.userInput };
      } catch {}
      observedDialogClosed.push({ id: c.id, closed });
      assert(text === c.expected, `${c.id}: #result is ${JSON.stringify(text)}, expected ${JSON.stringify(c.expected)}`);
      prevText = text;
      detail.push({ id: c.id, opened: openedInfo, result: text, closed });
    }
    await Promise.race([Promise.allSettled(pending), sleep(500)]);
    return detail;
  });

  await runCheck('dialog_closed', async () => {
    const byId = Object.fromEntries(observedDialogClosed.map((x) => [x.id, x.closed]));
    assert(observedDialogClosed.length === 3, `dialogs check did not observe all 3 cases: ${JSON.stringify(observedDialogClosed)}`);
    assert(byId.alert && byId.alert.result === true, `alert closed event ${JSON.stringify(byId.alert)}`);
    assert(byId.confirm && byId.confirm.result === false, `confirm closed event ${JSON.stringify(byId.confirm)}`);
    assert(byId.prompt && byId.prompt.result === true, `prompt closed event ${JSON.stringify(byId.prompt)}`);
    assert(byId.prompt.userInput === 'typed answer', `prompt userInput ${JSON.stringify(byId.prompt.userInput)}`);
    return { alert: byId.alert, confirm: byId.confirm, prompt: byId.prompt };
  });

  await runCheck('failed_navigation', async () => {
    await goto('/static');
    const before = await evaluate('location.href');
    const r1 = await cdp.send('Page.navigate', { url: 'http://127.0.0.1:1/' }, sid, 6000);
    const err1 = r1.errorText || '';
    await sleep(300);
    const after1 = await evaluate('location.href');
    const r2 = await cdp.send('Page.navigate', { url: 'http://nonexistent.invalid/' }, sid, 8000);
    const err2 = r2.errorText || '';
    await sleep(300);
    const after2 = await evaluate('location.href');
    assert(err1.length > 0, `127.0.0.1:1 errorText empty (result ${JSON.stringify(r1)})`);
    assert(after1 === before, `url changed after failed nav 1: ${JSON.stringify(after1)} expected ${JSON.stringify(before)}`);
    assert(err2.length > 0, `nonexistent.invalid errorText empty (result ${JSON.stringify(r2)})`);
    assert(after2 === before, `url changed after failed nav 2: ${JSON.stringify(after2)} expected ${JSON.stringify(before)}`);
    return { before, refusedErrorText: err1, afterFirst: after1, dnsErrorText: err2, afterSecond: after2 };
  });

  await runCheck('stop_loading', async () => {
    await goto('/static');
    const nav = await cdp.send('Page.navigate', { url: `${FIXTURE}/slow` }, sid, 5000);
    assert(!nav.errorText, `navigate /slow errorText ${nav.errorText}`);
    await sleep(500);
    const stopStart = Date.now();
    await cdp.send('Page.stopLoading', {}, sid);
    const stopMs = Date.now() - stopStart;
    const st = await waitFor(async () => {
      const v = await evaluate('({ text: document.body ? document.body.innerText : "", title: document.title, state: document.readyState, href: location.href })');
      return v.text.includes('still loading') ? v : false;
    }, 1500);
    return { stopMs, title: st.title, readyState: st.state, href: st.href, text: st.text };
  });

  await runCheck('https', async () => {
    const attempts = [];
    const tryOne = async (url) => {
      const rec = { url, ok: false };
      attempts.push(rec);
      try {
        const r = await cdp.send('Page.navigate', { url }, sid, 9000);
        if (r.errorText) {
          rec.error = r.errorText;
          return false;
        }
        const st = await waitFor(async () => {
          const v = await evaluate('({ href: location.href, title: document.title, ready: document.readyState })');
          return v.href.startsWith('https://') && v.title.trim().length > 0 && v.ready === 'complete' ? v : false;
        }, 8000);
        rec.ok = true;
        rec.finalUrl = st.href;
        rec.title = st.title;
        return true;
      } catch (e) {
        rec.error = String(e?.message || e);
        try { rec.currentUrl = await evaluate('location.href'); } catch {}
        return false;
      }
    };
    if (!(await tryOne('https://example.com/'))) {
      await tryOne('https://example.org/');
    }
    const winner = attempts.find((a) => a.ok);
    assert(winner, `no https navigation succeeded: ${JSON.stringify(attempts)}`);
    return { which: winner.url, finalUrl: winner.finalUrl, title: winner.title, attempts };
  });

  await runCheck('popup_tab', async () => {
    await goto('/popup');
    const createdStart = targetCreated.length;
    const infoStart = targetInfoChanged.length;
    try {
      await clickElement('#popup-link');
      let created = null;
      try {
        created = await waitFor(() => targetCreated.slice(createdStart).find((e) => e.targetInfo.type === 'page' && e.targetInfo.openerId === pageTarget), 5000);
      } catch {
        fail({
          reason: 'no Target.targetCreated page target with openerId equal to the main target',
          mainTarget: pageTarget,
          created: targetCreated.slice(createdStart).map((e) => ({ type: e.targetInfo.type, url: e.targetInfo.url, openerId: e.targetInfo.openerId, targetId: e.targetInfo.targetId })),
        });
      }
      const popupTarget = created.targetInfo.targetId;
      ownTargets.add(popupTarget);
      let located = null;
      try {
        located = await waitFor(() => targetInfoChanged.slice(infoStart).find((e) => e.targetInfo.targetId === popupTarget && String(e.targetInfo.url).includes('/static2?popup=1')), 5000);
      } catch {}
      const evidence = {
        mainTarget: pageTarget,
        createdEvent: { targetId: popupTarget, type: created.targetInfo.type, url: created.targetInfo.url, openerId: created.targetInfo.openerId },
        locatedEvent: located ? { via: 'Target.targetInfoChanged', url: located.targetInfo.url, title: located.targetInfo.title } : null,
        popupTitle: null,
        mainAfterClose: null,
      };
      try {
        const att = await cdp.send('Target.attachToTarget', { targetId: popupTarget, flatten: true });
        evidence.popupTitle = await waitFor(async () => {
          const t = await evaluate('document.title', att.sessionId);
          return t === 'Static two' ? t : false;
        }, 5000);
      } catch (e) {
        evidence.attachError = String(e?.message || e);
      } finally {
        try { await cdp.send('Target.closeTarget', { targetId: popupTarget }, undefined, 3000); } catch {}
      }
      await sleep(200);
      try {
        evidence.mainAfterClose = await evaluate('({ href: location.href, title: document.title })');
      } catch (e) {
        evidence.mainAfterClose = { error: String(e?.message || e) };
      }
      // engine reports new targets with an empty url in targetCreated and fills it in via targetInfoChanged
      const createdOk = String(created.targetInfo.url).includes('/static2?popup=1')
        || String(located?.targetInfo?.url || '').includes('/static2?popup=1');
      if (!createdOk) {
        fail({ reason: 'popup target never reported /static2?popup=1 via targetCreated or targetInfoChanged', ...evidence });
      }
      if (evidence.popupTitle !== 'Static two') {
        fail({ reason: 'popup title was not "Static two"', ...evidence });
      }
      if (evidence.mainAfterClose?.href !== `${FIXTURE}/popup`) {
        fail({ reason: 'main target did not evaluate correctly after popup close', ...evidence });
      }
      return evidence;
    } finally {
      for (const e of targetCreated.slice(createdStart)) {
        if (e.targetInfo.openerId === pageTarget && e.targetInfo.targetId) ownTargets.add(e.targetInfo.targetId);
      }
    }
  });

  await runCheck('tabs', async () => {
    const destStart = targetDestroyed.length;
    const created = await cdp.send('Target.createTarget', { url: `${FIXTURE}/token` });
    const tokenTarget = created.targetId;
    ownTargets.add(tokenTarget);
    const att = await cdp.send('Target.attachToTarget', { targetId: tokenTarget, flatten: true });
    const title = await waitFor(async () => {
      const t = await evaluate('document.title', att.sessionId);
      return typeof t === 'string' && t.startsWith('Token ') ? t : false;
    }, 5000);
    await cdp.send('Target.closeTarget', { targetId: tokenTarget });
    const destroyed = await waitFor(() => targetDestroyed.slice(destStart).find((e) => e.targetId === tokenTarget), 3000);
    return { targetId: tokenTarget, title, destroyedEvent: destroyed };
  });

  await runCheck('download', async () => {
    fs.mkdirSync(DOWNLOAD_DIR, { recursive: true });
    fs.rmSync(DOWNLOAD_FILE, { force: true });
    downloadEvents.length = 0;
    try {
      await cdp.send('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: DOWNLOAD_DIR, eventsEnabled: true });
      await goto('/download');
      await clickElement('#dl');
      let completed = null;
      try {
        completed = await waitFor(() => downloadEvents.find((e) => e.event === 'progress' && e.state === 'completed'), 3000);
      } catch {}
      const events = downloadEvents.map((e) => ({ ...e }));
      assert(completed, `no completed Browser.downloadProgress event; events=${JSON.stringify(events)}`);
      let content = null;
      let exists = false;
      try {
        await waitFor(() => fs.existsSync(DOWNLOAD_FILE), 1000);
        exists = true;
        content = fs.readFileSync(DOWNLOAD_FILE, 'utf8');
      } catch {}
      const files = fs.existsSync(DOWNLOAD_DIR) ? fs.readdirSync(DOWNLOAD_DIR) : [];
      assert(exists, `download file missing at ${DOWNLOAD_FILE}; dir has ${JSON.stringify(files)}; events=${JSON.stringify(events)}`);
      assert(content.startsWith('bloodline fixture download'), `file content ${JSON.stringify(content)}`);
      return { events, file: DOWNLOAD_FILE, size: content.length, content: content.trim() };
    } finally {
      fs.rmSync(DOWNLOAD_FILE, { force: true });
    }
  });

  await runCheck('scroll', async () => {
    await goto('/long');
    const before = await evaluate('window.scrollY');
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: 500, y: 400, deltaX: 0, deltaY: 400 }, sid);
    const after = await waitFor(async () => {
      const y = await evaluate('window.scrollY');
      return y > 0 ? y : false;
    }, 1000);
    return { before, after };
  });

  await runCheck('find_selection', async () => {
    await goto('/static');
    const sel = await evaluate(`(() => {
      const node = document.getElementById('heading').firstChild;
      const text = node.nodeValue;
      const at = text.indexOf('Static');
      const range = document.createRange();
      range.setStart(node, at);
      range.setEnd(node, at + 'Static'.length);
      const s = window.getSelection();
      s.removeAllRanges();
      s.addRange(range);
      return String(window.getSelection());
    })()`);
    assert(typeof sel === 'string' && sel.startsWith('Static'), `selection is ${JSON.stringify(sel)}`);
    return { selection: sel };
  });
}

try {
  await main();
} catch (e) {
  results.push({ name: 'setup', ok: false, detail: String(e?.message || e) });
} finally {
  if (cdp) {
    for (const targetId of [...ownTargets].reverse()) {
      try { await cdp.send('Target.closeTarget', { targetId }, undefined, 1500); } catch {}
    }
    cdp.close();
  }
}

const passCount = results.filter((r) => r.ok).length;
const failCount = results.length - passCount;
console.log(JSON.stringify({ engine: engineLabel, pass: passCount, fail: failCount, results }, null, 2));
process.exitCode = failCount > 0 ? 1 : 0;

// local fixture site for browsing checks: static, JS app, forms, redirects, failures, dialogs.
// usage: node tools/fixture-site.mjs [port]   (binds 127.0.0.1 only)

import http from 'node:http';
import { randomBytes } from 'node:crypto';

const PORT = Number(process.argv[2] || 8765);
const HOST = '127.0.0.1';

const page = (title, body, head = '') =>
  `<!doctype html><html><head><meta charset="utf-8"><title>${title}</title><style>
  body{font:16px/1.5 system-ui,sans-serif;max-width:760px;margin:24px auto;padding:0 16px}
  code,pre{background:#f2f2f2;padding:2px 5px;border-radius:3px}
  .box{border:1px solid #ccc;padding:12px;margin:12px 0;border-radius:4px}
  </style>${head}</head><body>${body}</body></html>`;

const index = page('fixture index', `
  <h1>bloodline fixture index</h1>
  <ul>
    <li><a href="/static">static page</a></li>
    <li><a href="/static2">second static page</a></li>
    <li><a href="/token">token page (changes every load)</a></li>
    <li><a href="/app">javascript app</a></li>
    <li><a href="/form">form</a></li>
    <li><a href="/redirect">redirect</a></li>
    <li><a href="/long">long page</a></li>
    <li><a href="/dialog">dialogs</a></li>
    <li><a href="/popup">popup link</a></li>
    <li><a href="/slow">slow page</a></li>
    <li><a href="/download">download</a></li>
    <li><a href="/fail">failing navigation</a></li>
    <li><a href="/no-outline">no outline page</a></li>
    <li><a href="/shadow">shadow root page</a></li>
  </ul>`);

const static1 = page('Static fixture', `
  <h1 id="heading">Static fixture page</h1>
  <p id="para">plain html, no script. the quick brown fox jumps over the lazy dog.</p>
  <p><a id="next" href="/static2">go to static two</a> | <a href="/">index</a></p>`);

const static2 = page('Static two', `
  <h1>Static page two</h1>
  <p>second page for back and forward checks.</p>
  <p><a href="/static">back to static one</a> | <a href="/">index</a></p>`);

const app = page('JS app loading', `
  <h1>javascript app</h1>
  <div class="box">
    <input id="name" placeholder="type here" autocomplete="off">
    <div>mirror: <span id="mirror"></span></div>
  </div>
  <div class="box">
    <button id="add">add item</button>
    <span id="count">0</span> items
    <ul id="items"></ul>
  </div>
  <div class="box">
    <a href="#one" id="tab-one">tab one</a> | <a href="#two" id="tab-two">tab two</a>
    <div id="tabview">none</div>
  </div>
  <script>
  const items = [];
  function render() {
    document.getElementById('items').innerHTML = items.map((t) => '<li>' + t + '</li>').join('');
    document.getElementById('count').textContent = String(items.length);
  }
  document.getElementById('name').addEventListener('input', (e) => {
    document.getElementById('mirror').textContent = e.target.value;
  });
  document.getElementById('add').addEventListener('click', () => {
    const v = document.getElementById('name').value || 'blank';
    items.push(v);
    render();
  });
  function route() {
    const h = location.hash || '#none';
    document.getElementById('tabview').textContent = h;
    document.title = 'JS app ' + h;
  }
  window.addEventListener('hashchange', route);
  route();
  setTimeout(() => { document.getElementById('count').dataset.ready = '1'; }, 150);
  </script>`);

const tokenPage = () => {
  const token = randomBytes(4).toString('hex').toUpperCase();
  return page(`Token ${token}`, `
  <h1 id="token">token ${token}</h1>
  <p>each load gets a new token. reload should change it.</p>
  <p><a href="/">index</a></p>`);
};

const form = page('Form fixture', `
  <h1>form fixture</h1>
  <form id="getform" action="/echo" method="get">
    <p><label>name <input id="q" name="q" autocomplete="off"></label></p>
    <p><label>note <textarea id="note" name="note"></textarea></label></p>
    <p><label>color
      <select id="color" name="color"><option value="red">red</option><option value="green">green</option><option value="blue">blue</option></select>
    </label></p>
    <p><label><input id="agree" type="checkbox" name="agree" value="yes"> agree</label></p>
    <p><button id="send" type="submit">send get</button></p>
  </form>
  <form id="postform" action="/echo" method="post">
    <p><label>post text <input id="ptext" name="ptext" autocomplete="off"></label></p>
    <p><button id="postsend" type="submit">send post</button></p>
  </form>
  <p><a href="/">index</a></p>`);

const longBody = Array.from({ length: 80 }, (_, i) =>
  `<p id="p${i}">paragraph ${i}. ${'filler words that make the page tall enough to scroll. '.repeat(3)}</p>`).join('');
const long = page('Long fixture', `
  <h1>long fixture</h1>
  <p><a id="bottom-link" href="#p79">jump to the bottom</a></p>
  ${longBody}
  <p><a id="top-link" href="#p0">back to the top</a></p>`);

const dialog = page('Dialog fixture', `
  <h1>dialog fixture</h1>
  <p><button id="alert">alert</button> <button id="confirm">confirm</button> <button id="prompt">prompt</button></p>
  <pre id="result">no dialog result yet</pre>
  <script>
    const out = document.getElementById('result');
    document.getElementById('alert').onclick = () => { alert('hello from alert'); out.textContent = 'alert returned'; };
    document.getElementById('confirm').onclick = () => { out.textContent = 'confirm returned ' + confirm('are you sure?'); };
    document.getElementById('prompt').onclick = () => { out.textContent = 'prompt returned ' + JSON.stringify(prompt('type something', 'default')); };
  </script>
  <p><a href="/">index</a></p>`);

const popup = page('Popup fixture', `
  <h1>popup fixture</h1>
  <p><a id="popup-link" target="_blank" href="/static2?popup=1">open popup tab</a></p>
  <p><a href="/">index</a></p>`);

const slow = page('Slow fixture', `
  <h1>slow fixture</h1>
  <p>this page finished slowly on purpose.</p>`);

const download = page('Download fixture', `
  <h1>download fixture</h1>
  <p><a id="dl" download="fixture.txt" href="/download/fixture.txt">download fixture.txt</a></p>
  <p><a href="/">index</a></p>`);

const noOutline = page('No outline fixture', `
  <h1>no outline fixture</h1>
  <p>page CSS removes every focus outline. the shell focus fallback should still draw a ring.</p>
  <div class="box">
    <p><label>text <input id="no-outline-input" autocomplete="off"></label></p>
    <p><button id="no-outline-button" type="button">press me</button></p>
    <p><a id="no-outline-link" href="#no-outline-link">focusable link</a></p>
    <p>activations: <span id="no-outline-count">0</span> | typed: <span id="no-outline-mirror"></span></p>
  </div>
  <script>
    let noOutlineCount = 0;
    const noOutlineOut = document.getElementById('no-outline-count');
    const bump = () => { noOutlineOut.textContent = String(++noOutlineCount); };
    document.getElementById('no-outline-input').addEventListener('input', (e) => {
      document.getElementById('no-outline-mirror').textContent = e.target.value;
    });
    document.getElementById('no-outline-button').addEventListener('click', bump);
    document.getElementById('no-outline-link').addEventListener('click', (e) => { e.preventDefault(); bump(); });
  </script>
  <p><a href="/">index</a></p>`, '<style>*:focus, *:focus-visible { outline: none !important; }</style>');

const shadow = page('Shadow fixture', `
  <h1>shadow fixture</h1>
  <p>controls inside an open shadow root. the shell focus fallback should outline them on keyboard focus.</p>
  <div class="box">
    <x-field></x-field>
  </div>
  <p><a href="/">index</a></p>
  <script>
    customElements.define('x-field', class extends HTMLElement {
      constructor() {
        super();
        const root = this.attachShadow({ mode: 'open' });
        root.innerHTML = '<style>label{display:block;margin:8px 0}</style>'
          + '<label>shadow text <input id="s-input" autocomplete="off"></label>'
          + '<label><button id="s-button" type="button">shadow button</button></label>'
          + '<label><a id="s-link" href="#shadow-link">shadow link</a></label>'
          + '<p>activations: <span id="s-count">0</span> | typed: <span id="s-mirror"></span></p>';
        let count = 0;
        const out = root.getElementById('s-count');
        const mirror = root.getElementById('s-mirror');
        root.getElementById('s-input').addEventListener('input', (e) => { mirror.textContent = e.target.value; });
        root.getElementById('s-button').addEventListener('click', () => { out.textContent = String(++count); });
        root.getElementById('s-link').addEventListener('click', (e) => { e.preventDefault(); out.textContent = String(++count); });
      }
    });
  </script>`);

const handler = (req, res) => {
  const url = new URL(req.url, `http://${HOST}:${PORT}`);
  const p = url.pathname;
  console.log(new Date().toISOString(), req.method, req.url);
  const send = (status, body, type = 'text/html; charset=utf-8', extra = {}) => {
    res.writeHead(status, { 'content-type': type, 'cache-control': 'no-store', ...extra });
    res.end(body);
  };
  if (p === '/') return send(200, index);
  if (p === '/static') return send(200, static1);
  if (p === '/static2') return send(200, static2);
  if (p === '/token') return send(200, tokenPage());
  if (p === '/app') return send(200, app);
  if (p === '/form') return send(200, form);
  if (p === '/long') return send(200, long);
  if (p === '/dialog') return send(200, dialog);
  if (p === '/popup') return send(200, popup);
  if (p === '/slow') {
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
    res.write('<!doctype html><title>Slow fixture</title><h1>slow fixture</h1><p>still loading');
    setTimeout(() => { try { res.end('... done</p>'); } catch {} }, 4000);
    return;
  }
  if (p === '/redirect') {
    res.writeHead(302, { location: '/static?from=redirect' });
    return res.end();
  }
  if (p === '/echo') {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks).toString('utf8');
      const data = {
        method: req.method,
        path: url.pathname,
        query: Object.fromEntries(url.searchParams),
        body,
      };
      const worst = '<' + '/script>';
      const safe = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(worst, '');
      return send(200, page('Echo', `<h1>echo</h1><pre id="out">${safe(JSON.stringify(data, null, 2))}</pre><p><a href="/form">back to form</a></p>`));
    });
    return;
  }
  if (p === '/download') return send(200, download);
  if (p === '/no-outline') return send(200, noOutline);
  if (p === '/shadow') return send(200, shadow);
  if (p === '/download/fixture.txt') {
    return send(200, 'bloodline fixture download\n', 'text/plain; charset=utf-8', {
      'content-disposition': 'attachment; filename="fixture.txt"',
    });
  }
  if (p === '/fail') {
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': '500' });
    res.write('<!doctype html><title>should not finish</title><h1>cut off');
    setTimeout(() => res.destroy(), 50);
    return;
  }
  return send(404, page('Not found', '<h1>404</h1>'));
};

http.createServer(handler).listen(PORT, HOST, () => {
  console.log(`fixture site on http://${HOST}:${PORT}`);
});

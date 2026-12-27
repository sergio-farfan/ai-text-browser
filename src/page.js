// =============================================================================
//  Title        : atb page script
//  File         : src/page.js
//  Description  : Runs inside each page: finds the text and the controls, and
//                 carries out clicks and typing.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.0
//  Created      : 2026-12-27
//  Updated      : 2026-12-27
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Google Chrome 144 or later
// =============================================================================
// Runs in an isolated world of each frame: the page's own scripts can neither see nor change it.
(() => {
  if (globalThis.__atb) return;
  const MAX_NODES = 60000, MAX_ROWS = 400, MAX_VALUE = 4000;
  const BOLD = 1, ITALIC = 2, UNDER = 4, STRIKE = 8, CODE = 16;
  const SKIP = new Set(['script', 'style', 'noscript', 'template', 'head', 'meta', 'link', 'object', 'embed']);
  const ROLES = new Set(['button', 'link', 'tab', 'menuitem', 'menuitemcheckbox', 'menuitemradio', 'option', 'checkbox', 'radio', 'switch', 'combobox', 'treeitem']);
  const FIXED_VALUE = new Set(['date', 'time', 'datetime-local', 'month', 'week', 'color', 'range']);
  const NOT_TEXT = new Set(['checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'file', 'hidden']);

  const ids = new WeakMap(), els = new Map();
  let next = 0;
  const id = (el) => {
    let n = ids.get(el);
    if (!n) { n = ++next; ids.set(el, n); els.set(n, new WeakRef(el)); }
    return n;
  };
  const el = (n) => {
    const e = els.get(n)?.deref();
    if (!e || !e.isConnected) throw new Error('that element is no longer on the page');
    return e;
  };

  let timer = 0;
  const note = () => { if (!timer) timer = setTimeout(() => { timer = 0; globalThis.__atbNote?.('m'); }, 120); };
  const watched = new WeakSet();
  const observer = new MutationObserver(note);
  const watch = (root) => {
    if (watched.has(root)) return;
    watched.add(root);
    observer.observe(root, {
      subtree: true, childList: true, characterData: true, attributes: true,
      attributeFilter: ['class', 'style', 'hidden', 'open', 'disabled', 'value', 'href', 'alt', 'placeholder', 'aria-hidden', 'aria-expanded', 'aria-checked', 'aria-selected', 'aria-label', 'aria-modal'],
    });
    for (const type of ['input', 'change', 'toggle', 'load']) root.addEventListener(type, note, true);
  };

  const squash = (s) => s.replace(/\s+/g, ' ').trim();
  const kids = (e) => {
    if (e.shadowRoot) { watch(e.shadowRoot); return e.shadowRoot.childNodes; }
    if (e.localName === 'slot') { const a = e.assignedNodes({ flatten: true }); if (a.length) return a; }
    return e.childNodes;
  };
  const plain = (e, left = 300) => {
    let out = '';
    for (const k of kids(e)) {
      if (out.length > left) break;
      if (k.nodeType === 3) out += k.data;
      else if (k.nodeType === 1 && !SKIP.has(k.localName) && k.localName !== 'select' && k.localName !== 'textarea' && k.getAttribute('aria-hidden') !== 'true') {
        const st = getComputedStyle(k);
        if (st.display === 'none' || st.visibility === 'hidden') continue;
        const inner = k.localName === 'img' ? k.alt || '' : k.localName === 'svg' ? svgName(k) : plain(k, left);
        out += st.display.startsWith('inline') ? inner : ' ' + inner + ' ';
      }
    }
    return out;
  };
  const svgName = (e) => e.getAttribute('aria-label') || e.querySelector('title')?.textContent || '';
  const byIds = (e, attr) => (e.getAttribute(attr) || '').split(/\s+/).filter(Boolean)
    .map((i) => e.getRootNode().getElementById?.(i)).filter(Boolean).map((x) => squash(x.textContent)).join(' ');
  const label = (e) => squash(byIds(e, 'aria-labelledby') || e.getAttribute('aria-label') || (e.labels && [...e.labels].map((l) => plain(l)).join(' ')) || e.placeholder || e.title || e.name || '');
  const name = (e) => squash(byIds(e, 'aria-labelledby') || e.getAttribute('aria-label') || plain(e) || e.title || '');

  const snap = () => {
    const blocks = [], links = {};
    let cur = null, gap = false, count = 0, trunc = false;

    const flush = () => {
      const box = blocks.at(-1)?.s?.findLast((s) => s.c || s.x.trim());
      const words = cur && squash(cur.s.map((s) => s.x).join(''));
      if (words && (box?.c === 'check' || box?.c === 'radio') && box.p === words) {
        // A label styled as its own block still belongs beside its box.
        const s = blocks.at(-1).s;
        if (s.at(-1).c) s.push({ x: ' ', b: 0, r: 0 });
        s.push(...cur.s);
      } else if (cur?.t === 'pre' && !cur.g && blocks.at(-1)?.t === 'pre' && cur.s.length) {
        // Highlighters often make every line of code its own block.
        blocks.at(-1).s.push({ x: '\n', b: 0, r: 0 }, ...cur.s);
      } else if (cur && cur.s.some((s) => s.c || s.x.trim())) blocks.push(cur);
      else if (cur && cur.g) gap = true;
      cur = null;
    };
    const open = (c) => {
      if (!cur) {
        cur = { t: c.t || 'p', n: c.n || 0, i: c.i, q: c.q, g: gap, m: c.mark?.m || '', s: [] };
        if (c.mark) c.mark.m = '';
        gap = false;
      }
      return cur;
    };
    const spaced = () => { const l = cur?.s.at(-1); return !l || (!l.c && /\s$/.test(l.x)); };
    const text = (raw, c) => {
      if (c.hide) return;
      let x = c.pre ? raw : raw.replace(/[\s\u00a0]+/g, ' ');
      if (!c.pre && spaced()) x = x.trimStart();
      if (!x || (x === ' ' && !cur)) return;
      const s = open(c).s, last = s.at(-1);
      if (last && !last.c && last.b === c.b && last.r === c.r) last.x += x;
      else s.push({ x, b: c.b, r: c.r });
    };
    const space = (c, n = 1) => { if (cur && !spaced()) text(' '.repeat(n), { ...c, b: 0, r: 0, pre: true }); };
    const put = (span, c) => { if (!c.hide) open(c).s.push(span); };

    const control = (e, c) => {
      const tag = e.localName, type = tag === 'input' ? e.type : tag;
      if (type === 'hidden' || c.hide) return;
      const s = { r: id(e), x: '', b: 0, p: label(e), d: !!e.disabled };
      const w = Math.max(6, Math.min(60, Math.round(e.getBoundingClientRect().width / 9)));
      if (['button', 'submit', 'reset', 'image'].includes(type)) {
        s.c = 'btn';
        s.x = tag === 'button' ? name(e) : e.value || e.alt || { submit: 'Submit', reset: 'Reset' }[type] || '';
        if (e.hasAttribute('aria-expanded')) s.e = e.getAttribute('aria-expanded') === 'true';
        if (tag === 'button' && s.x.length > 120) return walkKids(e, { ...c, r: s.r });
        s.x ||= 'button';
      } else if (type === 'checkbox' || type === 'radio') { s.c = type === 'radio' ? 'radio' : 'check'; s.o = e.checked; }
      else if (type === 'select') { s.c = 'sel'; s.v = [...e.selectedOptions].map((o) => squash(o.label)).join(', '); }
      else if (type === 'file') { s.c = 'file'; s.v = [...e.files].map((f) => f.name).join(', '); }
      // A password never leaves the page: only whether the field is filled in.
      else if (type === 'password') { s.c = 'pass'; s.o = !!e.value; s.w = w; }
      else { s.c = tag === 'textarea' ? 'area' : 'text'; s.v = e.value.slice(0, MAX_VALUE); s.w = w; }
      if (s.p === s.x) s.p = '';
      space(c); put(s, c); space(c);
    };

    const isData = (t) => {
      const role = t.getAttribute('role');
      if (role === 'presentation' || role === 'none' || t.rows.length < 2 || t.querySelector('table,iframe,h1,h2,h3,textarea')) return false;
      let cells = 0, long = 0;
      for (const r of [...t.rows].slice(0, 20)) for (const d of r.cells) { cells++; if (d.textContent.length > 400) long++; }
      if (cells < t.rows.length * 1.5 || long > cells / 10) return false;
      return !!(t.tHead || t.caption || t.querySelector('th') || role === 'table' || role === 'grid' || t.border > 0);
    };
    const table = (t, c) => {
      flush();
      if (t.caption) { walkKids(t.caption, { ...c, b: c.b | ITALIC }); flush(); }
      const rows = [], g = gap;
      gap = false;
      for (const r of t.rows) {
        if (rows.length >= MAX_ROWS) { trunc = true; break; }
        if (getComputedStyle(r).display === 'none') continue;
        const row = [];
        for (const d of r.cells) {
          if (getComputedStyle(d).display === 'none') continue;
          walkKids(d, { ...c, inline: true, b: d.localName === 'th' ? c.b | BOLD : c.b, mark: null, i: 0, q: 0 });
          row.push({ s: cur ? cur.s : [], h: d.localName === 'th' });
          cur = null;
          for (let k = 1; k < Math.min(d.colSpan, 20); k++) row.push({ s: [], h: false });
        }
        if (row.length) rows.push(row);
      }
      if (rows.length) blocks.push({ t: 'table', i: c.i, q: c.q, g, rows });
      gap = true;
    };

    const walkKids = (e, c) => { for (const k of kids(e)) walk(k, c); };
    const walk = (node, c) => {
      if (node.nodeType === 3) return text(node.data, c);
      if (node.nodeType !== 1 || skip.has(node)) return;
      if (++count > MAX_NODES) { trunc = true; return; }
      const e = node, tag = e.localName;
      // Follows what a screen reader is given: aria-hidden is decoration, visually hidden text is content.
      if (SKIP.has(tag) || e.getAttribute('aria-hidden') === 'true') return;
      const st = getComputedStyle(e), disp = st.display;
      if (disp === 'none' || st.contentVisibility === 'hidden') return;
      if (disp === 'contents') return walkKids(e, c);
      const n = { ...c, hide: st.visibility !== 'visible' };

      if (tag === 'br') { if (cur) text('\n', { ...n, pre: true, b: 0, r: 0 }); return; }
      if (['input', 'select', 'textarea', 'button'].includes(tag)) return control(e, n);

      const role = e.getAttribute('role') || '';
      const inline = c.inline || disp.startsWith('inline') || disp.startsWith('ruby');
      const mt = parseFloat(st.marginTop) + parseFloat(st.paddingTop), mb = parseFloat(st.marginBottom) + parseFloat(st.paddingBottom);
      if (!inline) { flush(); if (mt >= 8) gap = true; } else if (disp !== 'inline') space(n, c.inline ? 2 : 1);
      else if (parseFloat(st.marginLeft) + parseFloat(st.paddingLeft) >= 4) space(n);

      if (st.fontWeight >= 600) n.b |= BOLD; else n.b &= ~BOLD;
      if (st.fontStyle === 'italic') n.b |= ITALIC;
      if (tag === 'del' || tag === 's') n.b |= STRIKE;
      if (tag === 'code' || tag === 'kbd' || tag === 'samp') n.b |= CODE;
      n.pre = /^(pre|break-spaces)/.test(st.whiteSpace) && st.whiteSpace !== 'pre-line';
      n.ptr = st.cursor === 'pointer';

      const editable = e.isContentEditable && !e.parentElement?.isContentEditable;
      if ((editable || role === 'textbox' || role === 'searchbox') && !n.hide) {
        put({ c: 'edit', r: id(e), x: '', b: 0, v: e.innerText.trim().slice(0, MAX_VALUE), p: label(e), w: 40 }, n);
        if (!inline) flush();
        return;
      }
      if (role === 'checkbox' || role === 'radio' || role === 'switch' || role === 'menuitemcheckbox' || role === 'menuitemradio') {
        n.r = id(e);
        put({ c: role.endsWith('radio') ? 'radio' : 'check', r: n.r, x: '', b: 0, p: label(e), o: e.getAttribute('aria-checked') === 'true' }, n);
        text(' ', n);
        walkKids(e, n);
        if (!inline) flush();
        return;
      }
      if (role === 'button' && !e.querySelector('a[href],button,input') && !n.hide) {
        const x = name(e);
        if (x && x.length <= 120) {
          const s = { c: 'btn', r: id(e), x, b: 0, p: '' };
          if (e.hasAttribute('aria-expanded')) s.e = e.getAttribute('aria-expanded') === 'true';
          space(n); put(s, n); space(n);
          if (!inline) flush();
          return;
        }
      }

      const link = tag === 'a' && e.hasAttribute('href');
      if (link || tag === 'summary' || ROLES.has(role) || e.hasAttribute('onclick') || (n.ptr && !c.ptr && !c.r && tag !== 'label' && tag !== 'body')) {
        n.r = id(e);
        if (link) links[n.r] = String(e.href).slice(0, 600);
      }

      switch (tag) {
        case 'hr': blocks.push({ t: 'hr', i: c.i, q: c.q, g: gap }); gap = false; return;
        case 'img': {
          const alt = squash(e.getAttribute('aria-label') || e.alt || '');
          if (alt) text('▣ ' + alt, { ...n, b: n.b | ITALIC });
          else if (n.r && !c.named) text('▣ image', n);
          if (!inline) flush();
          return;
        }
        case 'svg': { const x = squash(svgName(e)); if (x) text(x, n); return; }
        case 'video': case 'audio': text('▶ ' + (label(e) || tag), { ...n, r: id(e) }); if (!inline) flush(); return;
        case 'canvas': if (e.width > 60 && e.height > 40) text('▦ ' + (label(e) || 'drawing (v shows it)'), { ...n, r: id(e) }); return;
        case 'iframe': case 'frame': {
          const b = e.getBoundingClientRect();
          if (n.hide || b.width < 20 || b.height < 10) return;
          flush();
          blocks.push({ t: 'frame', r: id(e), i: c.i, q: c.q, g: gap, m: squash(e.title || '') });
          gap = false;
          return;
        }
        case 'table': if (isData(e)) return table(e, n); break;
        case 'details': if (!e.open) { for (const k of e.children) if (k.localName === 'summary') walk(k, n); flush(); return; } break;
        case 'summary': text(e.parentElement?.open ? '▾ ' : '▸ ', n); break;
        case 'blockquote': n.q = Math.min(c.q + 1, 20); break;
        case 'dd': n.i = Math.min(c.i + 1, 20); break;
      }
      const level = /^h[1-6]$/.test(tag) ? +tag[1] : role === 'heading' ? Math.min(6, Math.max(1, parseInt(e.getAttribute('aria-level'), 10) || 2)) : 0;
      if (level) { n.t = 'h'; n.n = level; n.b &= ~BOLD; if (!inline) gap = true; }
      if (tag === 'pre') n.t = 'pre';
      if (tag === 'li' && !c.inline) {
        const bullet = st.listStyleType !== 'none' || e.parentElement?.localName === 'ol';
        n.i = Math.min(c.i + (c.list ? 1 : 0), 20);
        n.mark = { m: !bullet ? '' : e.parentElement?.localName === 'ol' ? e.value + '.' : '•' };
        if (e.parentElement?.localName === 'ol' && !e.value) n.mark.m = [...e.parentElement.children].indexOf(e) + 1 + '.';
        n.list = true;
      }

      // One visual row (a toolbar, a menu, a layout-table row) reads as one line.
      const row = (/flex/.test(disp) && !st.flexDirection.startsWith('column')) || /grid/.test(disp) || tag === 'tr' || tag === 'ul';
      if (row && !c.inline && e.childElementCount > 1 && e.getBoundingClientRect().height <= (tag === 'ul' ? 44 : 64)) n.inline = true;

      const before = blocks.length, chars = cur ? cur.s.length + (cur.s.at(-1)?.x.length || 0) : 0;
      walkKids(e, n);
      if (n.r && n.r !== c.r && before === blocks.length && chars === (cur ? cur.s.length + (cur.s.at(-1)?.x.length || 0) : 0)) {
        const x = squash(e.getAttribute('aria-label') || e.title || (link ? decodeURIComponentSafe(e.href) : ''));
        if (x) text(x, n);
      }
      if (!inline) { flush(); if (mb >= 8 || level) gap = true; } else if (disp !== 'inline') space(n, c.inline ? 2 : 1);
      else if (parseFloat(st.marginRight) + parseFloat(st.paddingRight) >= 4) space(n);
    };
    const decodeURIComponentSafe = (h) => { try { return decodeURIComponent(h.split(/[?#]/)[0].split('/').filter(Boolean).at(-1) || h).slice(0, 60); } catch { return h.slice(0, 60); } };

    const skip = new Set();
    const root = { b: 0, r: 0, i: 0, q: 0, pre: false, inline: false, hide: false, ptr: false, list: false, mark: null };
    watch(document);
    const modals = [...document.querySelectorAll('dialog:modal, [aria-modal="true"]')].filter((m) => m.checkVisibility({ visibilityProperty: true, opacityProperty: true }));
    for (const m of modals) {
      if (modals.some((o) => o !== m && o.contains(m))) continue;
      blocks.push({ t: 'hr', i: 0, q: 0, g: false, m: 'dialog' });
      walk(m, root); flush();
      skip.add(m);
      blocks.push({ t: 'hr', i: 0, q: 0, g: false, m: 'page' });
    }
    if (document.body) { if (document.body.localName === 'frameset') for (const f of document.querySelectorAll('frame')) walk(f, root); else walk(document.body, root); }
    flush();
    return { title: document.title, url: location.href, blocks, links, trunc };
  };

  const fire = (e) => { for (const t of ['input', 'change']) e.dispatchEvent(new Event(t, { bubbles: true, composed: true })); };
  let doc = 0;
  const api = {
    id, el, snap,
    open(token) { return doc ||= token; },
    // Every action goes through here, so that a number from another document stops before it acts.
    of(token, n) {
      if (token !== doc) throw new Error('[e' + n + '] was on an earlier page');
      return api;
    },
    point(n) {
      const e = el(n);
      const seen = (r) => r.width > 0 && r.height > 0;
      const inView = (r) => seen(r) && r.top >= 0 && r.left >= 0 && r.bottom <= innerHeight && r.right <= innerWidth;
      if (!inView(e.getBoundingClientRect())) e.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      for (const r of e.getClientRects()) {
        if (!seen(r)) continue;
        const x = r.left + r.width / 2, y = r.top + r.height / 2;
        const hit = e.getRootNode().elementFromPoint(x, y);
        if (hit && (e.contains(hit) || hit.contains(e))) return { x, y, ok: true };
      }
      return { x: 0, y: 0, ok: false };
    },
    click(n) { el(n).click(); },
    offset(n) {
      const e = el(n), r = e.getBoundingClientRect(), s = getComputedStyle(e);
      return [r.left + e.clientLeft + parseFloat(s.paddingLeft), r.top + e.clientTop + parseFloat(s.paddingTop)];
    },
    value(n) { return el(n).value ?? ''; },
    kind(n) {
      const e = el(n), role = e.getAttribute('role');
      if (e.localName === 'select') return { kind: 'list' };
      if (e.type === 'radio' || role === 'radio') return { kind: 'radio', on: e.checked ?? e.getAttribute('aria-checked') === 'true' };
      if (e.type === 'checkbox' || role === 'checkbox' || role === 'switch') return { kind: 'check', on: e.checked ?? e.getAttribute('aria-checked') === 'true' };
      return { kind: 'text' };
    },
    // With null it only focuses. Says what is left for the caller: nothing, typing over the
    // selected text, or typing at the end of a rich text editor, whose formatting would be lost
    // if its content were replaced.
    fill(n, v) {
      const e = el(n), rich = e.isContentEditable, input = e.localName === 'input';
      if (!rich && e.localName !== 'textarea' && !(input && !NOT_TEXT.has(e.type))) throw new Error('that is not a text field');
      if (e.disabled || e.readOnly) throw new Error('that field is read-only');
      e.scrollIntoView({ block: 'center', behavior: 'instant' });
      e.focus();
      const at = e.getRootNode().activeElement;
      if (!at || !(at === e || e.contains(at) || (rich && at.contains(e)))) throw new Error('that field does not take text');
      if (v === null) return 'nothing';
      if (input && FIXED_VALUE.has(e.type)) {
        const old = e.value;
        e.value = v;
        if (v && !e.value) { e.value = old; throw new Error('that value does not fit a ' + e.type + ' field'); }
        fire(e);
        return 'nothing';
      }
      if (rich) { const s = getSelection(); s.selectAllChildren(e); s.collapseToEnd(); return 'add'; }
      e.select();
      return 'replace';
    },
    options(n) {
      const e = el(n);
      if (e.localName !== 'select') throw new Error('not a list');
      return [...e.options].map((o) => ({ x: squash(o.label), o: o.selected, d: o.disabled }));
    },
    pick(n, i) {
      const e = el(n);
      if (!e.options?.[i]) throw new Error('no such option');
      if (e.multiple) e.options[i].selected = !e.options[i].selected; else e.selectedIndex = i;
      fire(e);
    },
    // Exactly these choices, whatever was chosen before.
    choose(n, wanted) {
      const e = el(n);
      if (!e.multiple && wanted.length !== 1) throw new Error('this list takes one option');
      if (e.multiple) for (const [i, o] of [...e.options].entries()) o.selected = wanted.includes(i);
      else e.selectedIndex = wanted[0];
      fire(e);
    },
    end() { const s = document.scrollingElement; s && s.scrollTo({ top: s.scrollHeight, behavior: 'instant' }); },
  };
  Object.defineProperty(globalThis, '__atb', { value: api });
})();

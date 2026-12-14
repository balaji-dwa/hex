(() => {
  const documentScope = randomToken();
  const MAX_TEXT = 16_384;
  const INPUT_TYPES = new Set(['text', 'search', 'url', 'tel', 'email']);

  let receipt;
  let viewportSeq = 0;
  let lastUrl;
  function changed() {
    viewportSeq = (viewportSeq + 1) >>> 0;
    lastUrl = location.href;
  }

  function trackViewport() {
    if (lastUrl !== undefined) {
      if (lastUrl !== location.href) changed();
      return;
    }
    lastUrl = location.href;
    for (const event of ['scroll', 'resize', 'popstate', 'hashchange', 'pageshow']) {
      window.addEventListener(event, changed, { capture: true, passive: true });
    }
    window.visualViewport?.addEventListener('resize', changed);
    window.visualViewport?.addEventListener('scroll', changed);
    window.navigation?.addEventListener('currententrychange', changed);
  }

  function randomToken() {
    return crypto.getRandomValues(new Uint32Array(4)).join('-');
  }

  function unavailable(reason) {
    return { status: 'unavailable', reason };
  }

  function isTextControl(node) {
    return node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement;
  }

  function editableSelection() {
    const node = document.activeElement;
    if (isTextControl(node)) {
      if (node.matches(':disabled') || node.readOnly ||
          (node instanceof HTMLInputElement && !INPUT_TYPES.has(node.type))) return null;
      const { selectionStart: start, selectionEnd: end, value } = node;
      // Chrome exposes no selection offsets for email inputs.
      if (start == null || end == null) return null;
      return { node, start, end, value, selected: value.slice(start, end) };
    }

    if (!node?.isContentEditable) return null;
    const selection = getSelection();
    if (selection?.rangeCount !== 1) return null;
    const range = selection.getRangeAt(0);
    if (!node.contains(range.startContainer) || !node.contains(range.endContainer)) return null;
    for (const region of node.querySelectorAll('[contenteditable="false" i]')) {
      if (range.intersectsNode(region)) return null;
    }

    const prefix = range.cloneRange();
    prefix.selectNodeContents(node);
    prefix.setEnd(range.startContainer, range.startOffset);
    const start = prefix.toString().length;
    const selected = range.toString();
    return {
      node, start, end: start + selected.length, value: node.textContent, selected, range,
      endpoints: [range.startContainer, range.startOffset, range.endContainer, range.endOffset],
    };
  }

  function sameSelection(current, saved) {
    return current?.node === saved.node && current.start === saved.start &&
      current.end === saved.end && current.value === saved.value &&
      (saved.endpoints?.every((part, index) => part === current.endpoints?.[index]) ?? true);
  }

  function boundedSelection(text) {
    // A UTF-16 cut must not leave the leading half of a surrogate pair in JSON.
    const bounded = text.length <= MAX_TEXT
      ? text
      : text.slice(0, MAX_TEXT).replace(/[\uD800-\uDBFF]$/, '');
    return bounded.toWellFormed();
  }

  function readSelection() {
    const current = editableSelection();
    const selection = current?.selected;
    receipt = current && selection.length <= MAX_TEXT && selection.isWellFormed()
      ? {
          id: `${documentScope}:${randomToken()}`,
          node: current.node,
          start: current.start,
          end: current.end,
          value: current.value,
          endpoints: current.endpoints,
        }
      : undefined;
    const active = document.activeElement;
    const plainSelection = isTextControl(active) || active?.isContentEditable
      ? ''
      : getSelection()?.toString() ?? '';
    return {
      status: 'verified',
      title: document.title.toWellFormed(),
      url: location.href,
      selection: boundedSelection(current?.selected ?? plainSelection),
      receipt: receipt?.id,
    };
  }

  function replaceSelection(message) {
    const saved = receipt;
    receipt = undefined;
    const current = editableSelection();
    if (!saved || message.receipt !== saved.id || !sameSelection(current, saved)) {
      return { status: 'conflict', reason: 'Selection changed or receipt expired' };
    }
    if (typeof message.text !== 'string' || message.text.length > MAX_TEXT) {
      return unavailable('Replacement exceeds the text limit');
    }

    const { node, start, end, value, range } = current;
    const text = message.text;
    const expected = value.slice(0, start) + text + value.slice(end);
    // A collapsed delete would remove text outside the receipt.
    if (expected === value) return { status: 'verified' };

    const matchesExpected = () => node.isConnected &&
      (range ? node.textContent : node.value) === expected;
    const command = text === '' ? 'delete' : 'insertText';
    try {
      document.execCommand(command, false, text);
    } catch {
      // The selection check below also guards against a partial edit.
    }
    if (matchesExpected()) return { status: 'verified', method: 'execCommand' };

    const afterCommand = editableSelection();
    if (!sameSelection(afterCommand, saved)) {
      return { status: 'unverifiable', method: 'execCommand' };
    }
    try {
      replaceThroughDom(afterCommand, text);
    } catch {
      return { status: 'unverifiable', method: 'fallback' };
    }
    return { status: matchesExpected() ? 'verified' : 'unverifiable', method: 'fallback' };
  }

  function replaceThroughDom({ node, start, end, range }, text) {
    if (range) {
      range.deleteContents();
      if (text !== '') {
        const inserted = document.createTextNode(text);
        range.insertNode(inserted);
        range.setStartAfter(inserted);
      }
      range.collapse(true);
    } else {
      node.setRangeText(text, start, end, 'end');
    }
    node.dispatchEvent(new InputEvent('input', {
      bubbles: true,
      composed: true,
      inputType: text === '' ? 'deleteContentBackward' : 'insertText',
      data: text === '' ? null : text,
    }));
  }

  const SAFE_ATTR_RE = /^[a-zA-Z0-9_-]{1,80}$/;

  function isOverlayOrRoot(node) {
    if (!(node instanceof Element)) return true;
    const tag = node.tagName.toLowerCase();
    if (tag === 'html' || tag === 'body') return true;
    return Boolean(node.closest?.('[data-site-draft-badge], .sl-edit-tag, .sl-top-progress'));
  }

  function isSensitiveField(node) {
    if (!(node instanceof Element)) return false;
    if (node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement || node instanceof HTMLSelectElement) {
      return true;
    }
    return Boolean(node.closest?.('input, textarea, select, [contenteditable="true"]'));
  }

  function buildSelector(el) {
    if (el.id && SAFE_ATTR_RE.test(el.id)) {
      const candidate = `#${el.id}`;
      try {
        if (document.querySelectorAll(candidate).length === 1) return candidate;
      } catch {}
    }
    for (const attr of ['data-testid', 'data-slide-id', 'data-section']) {
      const val = el.getAttribute(attr);
      if (val && SAFE_ATTR_RE.test(val)) {
        const candidate = `[${attr}="${val}"]`;
        try {
          if (document.querySelectorAll(candidate).length === 1) return candidate;
        } catch {}
      }
    }
    const parts = [];
    let cur = el;
    while (cur instanceof Element && parts.length < 4) {
      const tag = cur.tagName.toLowerCase();
      if (tag === 'html' || tag === 'body') break;
      if (cur.id && SAFE_ATTR_RE.test(cur.id)) {
        parts.unshift(`#${cur.id}`);
        break;
      }
      let seg = tag;
      const parent = cur.parentElement;
      if (parent) {
        const siblings = Array.from(parent.children).filter(child => child.tagName === cur.tagName);
        if (siblings.length > 1) seg += `:nth-of-type(${siblings.indexOf(cur) + 1})`;
      }
      parts.unshift(seg);
      cur = parent;
    }
    return parts.join(' > ');
  }

  function elementSummaryText(el) {
    if (isSensitiveField(el)) return '';
    const clone = el.cloneNode(true);
    if (clone instanceof Element) {
      for (const field of clone.querySelectorAll('input, textarea, select, script, style')) field.remove();
    }
    const raw = (clone.textContent || el.getAttribute('aria-label') || '').replace(/\s+/g, ' ').trim();
    if (!raw) return '';
    const clipped = raw.length <= 80 ? raw : `${raw.slice(0, 79).trimEnd()}…`;
    return clipped.toWellFormed();
  }

  const INLINE_LEAF_TAGS = new Set(['span', 'strong', 'em', 'b', 'i', 'small', 'label', 'svg', 'path', 'circle', 'rect']);

  function promoteTarget(node) {
    let cur = node;
    for (let depth = 0; depth < 3 && cur instanceof Element; depth++) {
      if (cur.id && SAFE_ATTR_RE.test(cur.id)) return cur;
      if (cur.getAttribute('data-testid') || cur.getAttribute('data-slide-id')) return cur;
      const tag = cur.tagName.toLowerCase();
      if (!INLINE_LEAF_TAGS.has(tag)) return cur;
      const parent = cur.parentElement;
      if (!parent || isOverlayOrRoot(parent)) return cur;
      cur = parent;
    }
    return cur;
  }

  function inspectPoints(message) {
    const rawRev = document.documentElement?.dataset?.siteRev;
    const parsedRev = rawRev && /^\d+$/.test(rawRev) ? Number(rawRev) : undefined;
    const siteRev = parsedRev && parsedRev > 0 && parsedRev <= 0xffffffff ? parsedRev : undefined;
    trackViewport();
    const points = Array.isArray(message.points) ? message.points : [];
    const hits = [];
    const vv = window.visualViewport;
    const vw = vv ? vv.width : window.innerWidth;
    const vh = vv ? vv.height : window.innerHeight;
    const vx = vv ? vv.offsetLeft : 0;
    const vy = vv ? vv.offsetTop : 0;
    const seen = new Set();
    const elements = [];
    for (const pt of points) {
      if (!pt || typeof pt !== 'object') continue;
      const entry = { point_id: pt.point_id, hit: null };
      if (Number.isInteger(pt.point_id) && pt.point_id >= 0 && pt.point_id <= 65535) {
        hits.push(entry);
      }
      let cx;
      let cy;
      if (Number.isFinite(pt.rx) && Number.isFinite(pt.ry)) {
        if (pt.rx < 0 || pt.rx > 1 || pt.ry < 0 || pt.ry > 1) continue;
        cx = vx + pt.rx * vw;
        cy = vy + pt.ry * vh;
      } else if (Number.isFinite(pt.x) && Number.isFinite(pt.y)) {
        cx = pt.x;
        cy = pt.y;
      } else {
        continue;
      }
      const stack = document.elementsFromPoint(cx, cy);
      const rawHit = stack.find(node => !isOverlayOrRoot(node));
      if (!rawHit) continue;
      const hit = promoteTarget(rawHit);
      const selector = buildSelector(hit);
      if (!selector) continue;
      entry.hit = {
        selector,
        tag: hit.tagName.toLowerCase(),
        text: elementSummaryText(hit),
      };
      if (!seen.has(selector)) elements.push(entry.hit);
      seen.add(selector);
    }
    return {
      status: 'verified',
      title: document.title.toWellFormed(),
      url: location.href,
      ...(siteRev ? { site_rev: siteRev } : {}),
      document_nonce: documentScope,
      viewport_seq: viewportSeq,
      caps: ['hits'],
      ...(hits.length ? { hits } : {}),
      elements,
    };
  }

  function findTarget(selector) {
    if (typeof selector !== 'string' || selector.length > 256) return null;
    return document.querySelector(selector);
  }

  function execute(message) {
    switch (message.op) {
      case 'read_selection':
        return readSelection();
      case 'replace_selection':
        return replaceSelection(message);
      case 'inspect_points':
        return inspectPoints(message);
      case 'click': {
        const target = findTarget(message.selector);
        if (!(target instanceof HTMLElement) || target.matches(':disabled')) {
          return unavailable('Click target is unavailable');
        }
        target.click();
        return { status: 'unverifiable', reason: 'Click dispatched' };
      }
      case 'scroll': {
        const target = message.selector == null
          ? document.scrollingElement
          : findTarget(message.selector);
        if (!target || !Number.isFinite(message.dy) || Math.abs(message.dy) > 10_000) {
          return unavailable('Scroll target or distance is unavailable');
        }
        const before = target.scrollTop;
        target.scrollBy({ top: message.dy, behavior: 'instant' });
        const after = target.scrollTop;
        return { status: before === after ? 'unverifiable' : 'verified', before, after };
      }
      case 'probe':
        return { status: 'verified', title: document.title.toWellFormed(), url: location.href };
      default:
        return unavailable('Unknown Chrome bridge operation');
    }
  }

  chrome.runtime.onMessage.addListener((message, sender, reply) => {
    if (sender.id !== chrome.runtime.id) return;
    try {
      reply(execute(message));
    } catch {
      reply(unavailable('The page could not perform the request'));
    }
  });

  chrome.runtime.sendMessage({ ready: true }).catch(() => {});
})();

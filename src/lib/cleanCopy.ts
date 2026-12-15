/**
 * Clean, CSS-free clipboard serialization for Seda.
 *
 * When a user highlights notes, Ask Seda replies, or transcripts and presses Ctrl+C,
 * Chromium/WebView2 normally copies computed inline styles (paper background, fonts,
 * colors, padding) and renders Seda's `.bullet` divs without native list markup.
 *
 * This module intercepts `copy` events outside editable inputs/textareas and writes
 * only bare semantic HTML (`<ul>`, `<li>`, `<h3>`, `<p>`, `<b>`, zero `style`/`class`
 * attributes) plus clean plain text (`- ` bullets) to the clipboard.
 */

export type Block =
  | { kind: "heading"; level: number; html: string; text: string }
  | { kind: "bullet"; depth: number; html: string; text: string }
  | { kind: "task"; depth: number; checked: boolean; html: string; text: string }
  | { kind: "para"; html: string; text: string };

const STRIP_SELECTOR = [
  "button.box",
  ".bubble-foot",
  ".bubble-copy",
  ".edited",
  ".srcs",
  ".cite",
  ".cite-btn",
  ".notes-legend",
  ".mtabs",
  ".mdoc-top",
  ".mdoc-tools",
  ".tab-caret-wrap",
  ".ask-thread-head",
  ".sugg-row",
  "form.askbar",
  "form.ask-form",
  ".chips",
  "script",
  "style",
  "svg",
].join(", ");

const BLOCK_CHILD_SELECTOR = "div, p, h1, h2, h3, h4, h5, h6, ul, ol, li, blockquote, pre";

export function escHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function rtlAttr(s: string): string {
  const m = s.match(/[A-Za-z\u0590-\u06FF\u0750-\u077F\u08A0-\u08FF\uFB50-\uFEFF]/);
  if (!m) return "";
  const code = m[0].charCodeAt(0);
  const isRtl =
    (code >= 0x0590 && code <= 0x06ff) ||
    (code >= 0x0750 && code <= 0x077f) ||
    (code >= 0x08a0 && code <= 0x08ff) ||
    (code >= 0xfb50 && code <= 0xfeff);
  return isRtl ? ' dir="rtl"' : "";
}

function inlineMdToHtml(s: string): string {
  const escaped = escHtml(s);
  const parts = escaped.split("**");
  if (parts.length % 2 === 0) return escaped;
  return parts.map((p, i) => (i % 2 === 1 && p ? `<b>${p}</b>` : p)).join("");
}

function stripInlineMd(s: string): string {
  const parts = s.split("**");
  if (parts.length % 2 === 0) return s;
  return parts.join("");
}

/** Parses plain/Markdown-like lines (such as Ask Seda replies) into semantic blocks. */
export function parseTextLinesToBlocks(rawText: string): Block[] {
  const blocks: Block[] = [];
  for (const raw of rawText.split(/\r?\n/)) {
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const indent = (raw.match(/^[ \t]*/)?.[0] ?? "").replace(/\t/g, "  ").length;
    const depth = Math.min(2, Math.floor(indent / 2));

    const heading = trimmed.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      const level = Math.min(6, Math.max(2, heading[1].length));
      const body = heading[2].trim();
      if (body) blocks.push({ kind: "heading", level, html: inlineMdToHtml(body), text: stripInlineMd(body) });
      continue;
    }

    const task = trimmed.match(/^[-*•]\s*\[( |x)\]\s*(.*)$/i);
    if (task) {
      const body = task[2].trim();
      if (body) {
        blocks.push({
          kind: "task",
          depth,
          checked: task[1].toLowerCase() === "x",
          html: inlineMdToHtml(body),
          text: stripInlineMd(body),
        });
      }
      continue;
    }

    const bullet = trimmed.match(/^[-*•]\s+(.*)$/);
    if (bullet) {
      const body = bullet[1].trim();
      if (body) blocks.push({ kind: "bullet", depth, html: inlineMdToHtml(body), text: stripInlineMd(body) });
      continue;
    }

    blocks.push({ kind: "para", html: inlineMdToHtml(trimmed), text: stripInlineMd(trimmed) });
  }
  return blocks;
}

/** Renders semantic blocks into bare HTML (zero style/class attributes) and clean plain text. */
export function renderBlocks(blocks: Block[]): { html: string; plain: string } {
  const htmlParts: string[] = [];
  const plainParts: string[] = [];
  // Each open <ul> entry tracks whether its last <li> is currently open.
  const openLists: boolean[] = [];
  let listBaseDepth: number | null = null;
  let prevKind: Block["kind"] | null = null;

  const closeLists = () => {
    while (openLists.length > 0) {
      if (openLists.pop()) htmlParts.push("</li>");
      htmlParts.push("</ul>");
    }
    listBaseDepth = null;
  };

  for (const b of blocks) {
    if (b.kind === "bullet" || b.kind === "task") {
      if (listBaseDepth === null) listBaseDepth = b.depth;
      const rel = Math.max(0, b.depth - listBaseDepth);
      const depth = Math.min(rel, openLists.length);

      while (openLists.length > depth + 1) {
        if (openLists.pop()) htmlParts.push("</li>");
        htmlParts.push("</ul>");
      }
      if (openLists.length === depth + 1) {
        if (openLists[depth]) htmlParts.push("</li>");
      } else {
        htmlParts.push(`<ul${rtlAttr(b.text)}>`);
        openLists.push(false);
      }

      const htmlBody = b.kind === "task" ? `${b.checked ? "☑" : "☐"} ${b.html}` : b.html;
      htmlParts.push(`<li${rtlAttr(b.text)}>${htmlBody}`);
      openLists[openLists.length - 1] = true;

      const prefix = "  ".repeat(depth);
      const plainLine =
        b.kind === "task"
          ? `${prefix}- [${b.checked ? "x" : " "}] ${b.text}`
          : `${prefix}- ${b.text}`;
      if (plainParts.length > 0) plainParts.push("\n");
      plainParts.push(plainLine);
      prevKind = b.kind;
      continue;
    }

    closeLists();

    if (b.kind === "heading") {
      htmlParts.push(`<h${b.level}${rtlAttr(b.text)}>${b.html}</h${b.level}>`);
      if (plainParts.length > 0) plainParts.push("\n\n");
      plainParts.push(b.text);
      prevKind = "heading";
      continue;
    }

    htmlParts.push(`<p${rtlAttr(b.text)}>${b.html}</p>`);
    if (plainParts.length > 0) {
      plainParts.push(prevKind === "heading" ? "\n" : "\n\n");
    }
    plainParts.push(b.text);
    prevKind = "para";
  }

  closeLists();
  return { html: htmlParts.join(""), plain: plainParts.join("") };
}

/** Converts bulleted / structured plain text (e.g. an Ask Seda reply) into clean, CSS-free HTML. */
export function textToRichHtml(text: string): string {
  return renderBlocks(parseTextLinesToBlocks(text)).html;
}

function serializeInline(node: Node): { html: string; text: string; hasFormatting: boolean } {
  if (node.nodeType === Node.TEXT_NODE) {
    const val = node.nodeValue ?? "";
    return { html: escHtml(val), text: val, hasFormatting: false };
  }
  if (node.nodeType === Node.DOCUMENT_FRAGMENT_NODE) {
    let html = "";
    let text = "";
    let hasFormatting = false;
    for (const child of Array.from(node.childNodes)) {
      const c = serializeInline(child);
      html += c.html;
      text += c.text;
      if (c.hasFormatting) hasFormatting = true;
    }
    return { html, text, hasFormatting };
  }
  if (node.nodeType !== Node.ELEMENT_NODE) {
    return { html: "", text: "", hasFormatting: false };
  }
  const el = node as Element;
  if (el.matches(STRIP_SELECTOR)) {
    return { html: "", text: "", hasFormatting: false };
  }
  const tag = el.tagName;
  if (tag === "BR") return { html: "<br>", text: "\n", hasFormatting: false };

  let html = "";
  let text = "";
  let hasFormatting = false;
  for (const child of Array.from(el.childNodes)) {
    const c = serializeInline(child);
    html += c.html;
    text += c.text;
    if (c.hasFormatting) hasFormatting = true;
  }
  if (!text) return { html: "", text: "", hasFormatting: false };
  if (tag === "B" || tag === "STRONG") return { html: `<b>${html}</b>`, text, hasFormatting: true };
  if (tag === "I" || tag === "EM") return { html: `<i>${html}</i>`, text, hasFormatting: true };
  if (tag === "CODE") return { html: `<code>${html}</code>`, text, hasFormatting: true };
  return { html, text, hasFormatting };
}

function depthOf(el: Element): number {
  const attr = el.getAttribute("data-depth");
  if (attr !== null && attr !== "") {
    const n = Number(attr);
    if (!Number.isNaN(n) && n >= 0) return Math.min(2, n);
  }
  const style = el.getAttribute("style") || "";
  const m = style.match(/margin-inline-start\s*:\s*(\d+)/i);
  if (m) {
    const px = Number(m[1]);
    if (px >= 32) return 2;
    if (px >= 12) return 1;
  }
  return el.classList.contains("sub") ? 1 : 0;
}

function extractTextPreservingNewlines(node: Node): string {
  if (node.nodeType === Node.TEXT_NODE) return node.nodeValue ?? "";
  if (node.nodeType === Node.DOCUMENT_FRAGMENT_NODE) {
    let out = "";
    for (const child of Array.from(node.childNodes)) {
      out += extractTextPreservingNewlines(child);
    }
    return out;
  }
  if (node.nodeType !== Node.ELEMENT_NODE) return "";
  const el = node as Element;
  if (el.matches(STRIP_SELECTOR)) return "";
  if (el.tagName === "BR") return "\n";
  let out = "";
  for (const child of Array.from(el.childNodes)) {
    out += extractTextPreservingNewlines(child);
  }
  return out;
}

function extractBlocksFromNode(node: Node, out: Block[], listDepth = 0): void {
  if (node.nodeType !== Node.ELEMENT_NODE) return;
  const el = node as Element;
  if (el.matches(STRIP_SELECTOR)) return;

  const tag = el.tagName;

  if (/^H[1-6]$/.test(tag)) {
    const inner = serializeInline(el);
    const text = inner.text.trim();
    if (text) out.push({ kind: "heading", level: Number(tag[1]), html: inner.html.trim(), text });
    return;
  }

  if (el.classList.contains("task")) {
    const inner = serializeInline(el);
    const text = inner.text.trim();
    if (text) {
      out.push({
        kind: "task",
        depth: depthOf(el),
        checked: el.classList.contains("done"),
        html: inner.html.trim(),
        text,
      });
    }
    return;
  }

  if (el.classList.contains("bullet")) {
    const inner = serializeInline(el);
    const text = inner.text.trim();
    if (text) out.push({ kind: "bullet", depth: depthOf(el), html: inner.html.trim(), text });
    return;
  }

  if (tag === "UL" || tag === "OL") {
    for (const child of Array.from(el.childNodes)) {
      extractBlocksFromNode(child, out, listDepth);
    }
    return;
  }

  if (tag === "LI") {
    let html = "";
    let text = "";
    const nestedLists: Element[] = [];
    for (const child of Array.from(el.childNodes)) {
      if (child.nodeType === Node.ELEMENT_NODE && ((child as Element).tagName === "UL" || (child as Element).tagName === "OL")) {
        nestedLists.push(child as Element);
      } else {
        const c = serializeInline(child);
        html += c.html;
        text += c.text;
      }
    }
    if (text.trim()) {
      out.push({ kind: "bullet", depth: Math.min(2, listDepth), html: html.trim(), text: text.trim() });
    }
    for (const nested of nestedLists) {
      extractBlocksFromNode(nested, out, listDepth + 1);
    }
    return;
  }

  if (el.classList.contains("line") || el.classList.contains("t-line")) {
    const who = (el.querySelector(".who")?.textContent ?? el.querySelector(".t-head span:first-child")?.textContent ?? "").trim();
    const time = (el.querySelector(".t")?.textContent ?? el.querySelector(".t-head span:last-child")?.textContent ?? "").trim();
    const say = (el.querySelector(".say")?.textContent ?? el.querySelector(".t-text")?.textContent ?? "").trim();
    if (who && say) {
      const label = time && time !== who ? `${who} (${time})` : who;
      out.push({ kind: "para", html: `<b>${escHtml(label)}:</b> ${escHtml(say)}`, text: `${label}: ${say}` });
      return;
    }
    const inner = serializeInline(el);
    if (inner.text.trim()) out.push({ kind: "para", html: inner.html.trim(), text: inner.text.trim() });
    return;
  }

  if (el.classList.contains("bubble") || el.classList.contains("ans")) {
    const raw = extractTextPreservingNewlines(el);
    if (raw.trim()) out.push(...parseTextLinesToBlocks(raw));
    return;
  }

  if (tag === "P") {
    const inner = serializeInline(el);
    const text = inner.text.trim();
    if (text) out.push({ kind: "para", html: inner.html.trim(), text });
    return;
  }

  if (el.querySelector(BLOCK_CHILD_SELECTOR)) {
    extractBlocksFromContainer(el, out, listDepth);
    return;
  }

  // Leaf container (e.g. a plain <div> wrapping text inside an Ask bubble)
  const raw = extractTextPreservingNewlines(el);
  if (!raw.trim()) return;
  if (raw.includes("\n") || /^\s*[-*•]\s+/m.test(raw)) {
    out.push(...parseTextLinesToBlocks(raw));
  } else {
    const inner = serializeInline(el);
    if (inner.text.trim()) out.push({ kind: "para", html: inner.html.trim(), text: inner.text.trim() });
  }
}

function extractBlocksFromContainer(container: Node, out: Block[], listDepth = 0): void {
  let inlineHtml = "";
  let inlineText = "";

  const flushInline = () => {
    const trimmed = inlineText.trim();
    if (!trimmed) {
      inlineHtml = "";
      inlineText = "";
      return;
    }
    if (inlineText.includes("\n") || /^\s*[-*•]\s+/m.test(inlineText)) {
      out.push(...parseTextLinesToBlocks(inlineText));
    } else {
      out.push({ kind: "para", html: inlineHtml.trim(), text: trimmed });
    }
    inlineHtml = "";
    inlineText = "";
  };

  for (const child of Array.from(container.childNodes)) {
    if (child.nodeType === Node.ELEMENT_NODE) {
      const el = child as Element;
      if (el.matches(STRIP_SELECTOR)) continue;
      if (el.matches(BLOCK_CHILD_SELECTOR) || el.classList.contains("bullet") || el.classList.contains("task") || el.classList.contains("bubble") || el.classList.contains("ans")) {
        flushInline();
        extractBlocksFromNode(el, out, listDepth);
        continue;
      }
    }
    const c = serializeInline(child);
    inlineHtml += c.html;
    inlineText += c.text;
  }
  flushInline();
}

function isEditableTarget(node: Node | null): boolean {
  if (!node) return false;
  const el = node.nodeType === Node.ELEMENT_NODE ? (node as Element) : node.parentElement;
  if (!el) return false;
  return !!el.closest("input, textarea, [contenteditable='true'], [contenteditable='']");
}

function blockFromFullAncestor(el: Element, frag: DocumentFragment): Block | null {
  const inner = serializeInline(frag);
  const text = inner.text.trim();
  if (!text) return null;
  if (/^H[1-6]$/.test(el.tagName)) {
    return { kind: "heading", level: Number(el.tagName[1]), html: inner.html.trim(), text };
  }
  if (el.classList.contains("task")) {
    return {
      kind: "task",
      depth: depthOf(el),
      checked: el.classList.contains("done"),
      html: inner.html.trim(),
      text,
    };
  }
  if (el.classList.contains("bullet")) {
    return { kind: "bullet", depth: depthOf(el), html: inner.html.trim(), text };
  }
  return null;
}

/** Builds clean clipboard payloads for the current DOM selection, or null to let native copy run. */
export function buildCleanCopyPayload(sel: Selection): { plain: string; html?: string } | null {
  if (sel.isCollapsed || sel.rangeCount === 0) return null;
  if (isEditableTarget(document.activeElement) || isEditableTarget(sel.anchorNode) || isEditableTarget(sel.focusNode)) {
    return null;
  }

  const range = sel.getRangeAt(0);
  const frag = range.cloneContents();

  // Remove any UI chrome nodes cloned into the fragment.
  const hadCites = !!frag.querySelector(".cite, .cite-btn");
  frag.querySelectorAll(STRIP_SELECTOR).forEach((n) => n.remove());
  // Merge adjacent text nodes created when an inline citation button between "Thursday " and "." is removed.
  frag.normalize();
  // Stripping inline citation buttons ("Thursday [1].") can leave a stray space before punctuation.
  if (hadCites) {
    const walker = document.createTreeWalker(frag, NodeFilter.SHOW_TEXT);
    let node: Node | null;
    while ((node = walker.nextNode())) {
      if (node.nodeValue) {
        node.nodeValue = node.nodeValue.replace(/[ \t]+([.,!?;:،؟])/g, "$1").replace(/ {2,}/g, " ");
      }
    }
  }

  const hasBlockElements = !!frag.querySelector(BLOCK_CHILD_SELECTOR);
  const commonEl =
    range.commonAncestorContainer.nodeType === Node.ELEMENT_NODE
      ? (range.commonAncestorContainer as Element)
      : range.commonAncestorContainer.parentElement;

  if (!hasBlockElements) {
    // Selection stayed within a single block or inline node.
    if (commonEl?.closest(".bubble, .ans")) {
      const raw = extractTextPreservingNewlines(frag);
      if (!raw.trim()) return null;
      if (raw.includes("\n") || /^\s*[-*•]\s+/m.test(raw)) {
        const blocks = parseTextLinesToBlocks(raw);
        const rendered = renderBlocks(blocks);
        return { plain: rendered.plain, html: rendered.html };
      }
      return { plain: raw };
    }

    const singleBlock = commonEl?.closest(".bullet, .task, h1, h2, h3, h4, h5, h6");
    if (singleBlock) {
      const fullText = extractTextPreservingNewlines(singleBlock).trim();
      const selText = extractTextPreservingNewlines(frag).trim();
      if (selText && selText === fullText) {
        const b = blockFromFullAncestor(singleBlock, frag);
        if (b) {
          const rendered = renderBlocks([b]);
          return { plain: rendered.plain, html: rendered.html };
        }
      }
    }

    const inline = serializeInline(frag);
    if (!inline.text) return null;
    return inline.hasFormatting
      ? { plain: inline.text, html: inline.html }
      : { plain: inline.text };
  }

  const blocks: Block[] = [];
  extractBlocksFromContainer(frag, blocks);
  if (blocks.length === 0) {
    const fallback = sel.toString().trim();
    return fallback ? { plain: fallback } : null;
  }

  const rendered = renderBlocks(blocks);
  return { plain: rendered.plain, html: rendered.html };
}

/** Installs a document-level copy handler that strips all CSS/backgrounds from copied content. */
export function installCleanCopy(): () => void {
  const onCopy = (e: ClipboardEvent) => {
    if (!e.clipboardData) return;
    const sel = window.getSelection();
    if (!sel) return;
    const payload = buildCleanCopyPayload(sel);
    if (!payload) return;
    e.preventDefault();
    e.clipboardData.setData("text/plain", payload.plain);
    if (payload.html) {
      e.clipboardData.setData("text/html", payload.html);
    }
  };
  document.addEventListener("copy", onCopy);
  return () => document.removeEventListener("copy", onCopy);
}

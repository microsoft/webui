// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { TemplateBlockMeta, TemplateMeta } from './template-types.js';
import { setTemplateContent } from './trusted-types-policy.js';

/** Immutable attributes needed to prepare one external component stylesheet. */
export interface TemplateStylesheetDescriptor {
  /** `crossorigin` attribute value. */
  readonly co: string | null;
  /** `disabled` flag. */
  readonly dis: boolean;
  /** Pre-order element ordinal inside template DOM. */
  readonly idx: number;
  readonly href: string;
  /** Whether the template fragment also contains inline `<style>` tags. */
  readonly inl: boolean;
  /** Whether the `<link>` carries attributes unsupported by constructable sheets. */
  readonly uns: boolean;
  readonly int: string;
  readonly med: string;
  readonly rp: string;
  readonly ttl: string;
  readonly typ: string;
}

type ForeignTemplateContent = readonly [
  namespace: string,
  localName: string,
  htmlEncoding: boolean,
  fragment: DocumentFragment,
];

const HTML_NAMESPACE = 'http://www.w3.org/1999/xhtml';
const MATH_NAMESPACE = 'http://www.w3.org/1998/Math/MathML';
const HTML_ENCODING = 'text/html';
const XHTML_ENCODING = 'application/xhtml+xml';
let emptyStylesheets: readonly TemplateStylesheetDescriptor[] | undefined;
let supportedLinkAttrs: Set<string> | undefined;
const templateFragmentCache = /* @__PURE__ */ new WeakMap<TemplateBlockMeta, DocumentFragment>();
let foreignTemplateContentCache: WeakMap<TemplateBlockMeta, ForeignTemplateContent[]> | undefined;

/**
 * Number a client-created subtree the way the compiler numbered the template.
 *
 * Cloned template DOM matches `h` node for node, so a plain pre-order walk
 * reproduces the compiled indices — no server markers are involved and nothing
 * needs to be skipped. Index `0` is the section root.
 */
export function collectTemplateElements(root: Node): Array<Node | undefined> {
  const elements: Array<Node | undefined> = [root];
  const stack: ChildNode[] = [];
  let child = root.firstChild;
  while (child) {
    if (child.nodeType === 1) {
      elements.push(child);
      if (child.firstChild) {
        if (child.nextSibling) stack.push(child.nextSibling);
        child = child.firstChild;
        continue;
      }
    }
    child = child.nextSibling ?? stack.pop() ?? null;
  }
  return elements;
}

/** Import cached template DOM into the document that will own the live instance. */
export function cloneTemplateContent(
  meta: TemplateBlockMeta,
  ownerDocument: Document,
  context?: Element,
): DocumentFragment {
  const namespace = foreignNamespace(context);
  const fragment = context && namespace
    ? getForeignTemplateFragment(meta, context, namespace)
    : getTemplateFragment(meta);
  return ownerDocument.importNode(fragment, true);
}

/** Preserve the insertion context while nested blocks are wired off-document. */
export function createTemplateContainer(ownerDocument: Document, context?: Element): Element {
  const namespace = foreignNamespace(context);
  if (!context || !namespace) {
    return ownerDocument.createElement('div');
  }
  const container = ownerDocument.createElementNS(namespace, context.localName);
  if (hasHtmlEncoding(context)) container.setAttribute('encoding', HTML_ENCODING);
  return container;
}

/** Materialize cached compiler HTML for client creation or stylesheet discovery. */
export function getTemplateFragment(meta: TemplateBlockMeta): DocumentFragment {
  let fragment = templateFragmentCache.get(meta);
  if (!fragment) {
    const template = document.createElement('template');
    setTemplateContent(template, meta);
    fragment = template.content;
    templateFragmentCache.set(meta, fragment);
  }
  return fragment;
}

/** Return external stylesheet descriptors discovered from the cached template fragment. */
export function getTemplateStylesheets(
  meta: TemplateBlockMeta,
): readonly TemplateStylesheetDescriptor[] | undefined {
  return collectStylesheetDescriptors(getTemplateFragment(meta));
}

/** Return whether template HTML may contain a `<link>` start tag. */
export function templateHtmlMayContainLink(html: string): boolean {
  return htmlMayContainStartTag(html, 'link');
}

/** Return whether template HTML may contain a `<link>` or `<style>` start tag. */
export function templateHtmlMayContainStyles(html: string): boolean {
  return templateHtmlMayContainLink(html) || htmlMayContainStartTag(html, 'style');
}

/** Test the root and its local blocks without materializing their DOM. */
export function templateHasMarkup(meta: TemplateMeta, check: (html: string) => boolean): boolean {
  if (check(meta.h)) return true;
  if (meta.b) for (const block of meta.b) if (check(block.h)) return true;
  return false;
}

/** Whether a link's rel tokens select an active stylesheet. */
export function isStylesheetRelation(link: HTMLLinkElement): boolean {
  return link.relList.contains('stylesheet') && !link.relList.contains('alternate');
}

/** Whether `code` is an HTML/CSS ASCII whitespace code unit. */
export function isAsciiWhitespace(code: number): boolean {
  return code === 9 || code === 10 || code === 12 || code === 13 || code === 32;
}

/** Match `text` at `start` against an ASCII-lowercase `name` without allocating. */
export function matchesAsciiLower(text: string, start: number, name: string): boolean {
  for (let i = 0; i < name.length; i++) {
    let code = text.charCodeAt(start + i);
    if (code >= 65 && code <= 90) code += 32;
    if (code !== name.charCodeAt(i)) return false;
  }
  return true;
}

/** Find an ASCII case-insensitive start tag; `name` must be lowercase. */
function htmlMayContainStartTag(html: string, name: string): boolean {
  const len = name.length;
  for (let i = html.indexOf('<'); i >= 0; i = html.indexOf('<', i + 1)) {
    if (!matchesAsciiLower(html, i + 1, name)) continue;
    const next = html.charCodeAt(i + 1 + len);
    if (next !== next || isAsciiWhitespace(next) || next === 47 || next === 62) return true;
  }
  return false;
}

function foreignNamespace(context?: Element): string | undefined {
  // Avoid a DOM namespace lookup on the common HTML path; cross-realm nodes use their URI.
  if (!context || context instanceof HTMLElement) return undefined;
  const namespace = context.namespaceURI;
  return namespace && namespace !== HTML_NAMESPACE ? namespace : undefined;
}

function hasHtmlEncoding(context: Element): boolean {
  const e = context.namespaceURI === MATH_NAMESPACE && context.localName === 'annotation-xml'
    ? context.getAttribute('encoding')?.toLowerCase()
    : '';
  return e === HTML_ENCODING || e === XHTML_ENCODING;
}

function getForeignTemplateFragment(
  meta: TemplateBlockMeta,
  context: Element,
  namespace: string,
): DocumentFragment {
  const localName = context.localName;
  const htmlEncoding = hasHtmlEncoding(context);
  const entries = foreignTemplateContentCache?.get(meta);
  const hit = entries?.find(e => e[0] === namespace && e[1] === localName && e[2] === htmlEncoding);
  if (hit) return hit[3];

  // Cached HTML-integration children must remain inert until imported into a live document.
  const template = document.createElement('template');
  const fragment = template.content;
  const container = createTemplateContainer(fragment.ownerDocument, context);
  setTemplateContent(container, meta);
  while (container.firstChild) fragment.appendChild(container.firstChild);
  const entry: ForeignTemplateContent = [namespace, localName, htmlEncoding, fragment];
  if (entries) entries.push(entry);
  else (foreignTemplateContentCache ??= new WeakMap()).set(meta, [entry]);
  return fragment;
}

function collectStylesheetDescriptors(
  fragment: DocumentFragment,
): readonly TemplateStylesheetDescriptor[] | undefined {
  const elements = fragment.querySelectorAll('*');
  let hasLink = false;
  let hasInlineStyles: boolean | undefined;
  let stylesheets: TemplateStylesheetDescriptor[] | undefined;
  for (let i = 0; i < elements.length; i++) {
    const element = elements[i];
    if (element.localName !== 'link') continue;
    hasLink = true;
    const link = element as HTMLLinkElement;
    if (!isStylesheetRelation(link)) continue;
    const href = link.getAttribute('href');
    if (!href) continue;
    hasInlineStyles ??= fragment.querySelector('style') !== null;
    (stylesheets ??= []).push({
      co: link.getAttribute('crossorigin'),
      dis: link.disabled,
      idx: i + 1,
      href,
      inl: hasInlineStyles,
      uns: containsUnsupportedAttributes(link),
      int: link.integrity,
      med: link.media,
      rp: link.referrerPolicy,
      ttl: link.title,
      typ: link.type,
    });
  }
  return stylesheets ?? (hasLink ? (emptyStylesheets ??= Object.freeze([])) : undefined);
}

function containsUnsupportedAttributes(link: HTMLLinkElement): boolean {
  const allowed = supportedLinkAttrs ??= new Set([
    'crossorigin', 'disabled', 'href', 'integrity',
    'media', 'referrerpolicy', 'rel', 'title', 'type',
  ]);
  for (const attr of link.attributes) {
    if (!allowed.has(attr.name)) return true;
  }
  return false;
}

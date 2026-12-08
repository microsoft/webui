// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { RouteChainEntry } from './cache.js';
import type { ComponentStyleResource } from './types.js';

/** Private renderer bridge: only the renderer installs native stylesheet elements. */
export interface DocumentLinkSource {
  catalog: {
    readonly resources: Map<string, ComponentStyleResource>;
    readonly closures: Map<string, readonly string[]>;
  };
  byId: Map<string, HTMLLinkElement>;
  uses: WeakMap<Node, Set<string>>;
  install(ids: readonly string[]): void;
  record(host: Element | undefined, ids: readonly string[], owner?: Node): void;
}

function apply(link: HTMLLinkElement, active: boolean): void {
  if (active && link.media === 'not all') link.removeAttribute('media');
  const sheet = link.sheet;
  if (sheet) {
    if (sheet.disabled === active) sheet.disabled = !active;
  } else if (!active) {
    // Keep an outstanding native request alive without applying its eventual response.
    link.media = 'not all';
  }
}

export class RouteLinks {
  private active = new Set<HTMLLinkElement>();
  private boundary?: Set<HTMLLinkElement>;
  private readonly record: DocumentLinkSource['record'];
  private readonly owners = new Set<Node>();
  private readonly failed = new WeakSet<EventTarget>();
  private readonly onError = (event: Event): void => {
    if (event.target instanceof HTMLLinkElement) this.failed.add(event.target);
  };

  constructor(private readonly source: DocumentLinkSource, private readonly entry: string, restarting: boolean) {
    if (restarting) {
      for (const link of source.byId.values()) {
        if (link.media !== 'not all' && !link.sheet?.disabled) this.active.add(link);
      }
    }
    // Capture errors even after a particular navigation stopped waiting.
    document.addEventListener('error', this.onError, true);
    this.record = source.record;
    source.record = (host, ids) => {
      if (!host || !ids.length) return;
      const owner = host.closest('webui-route,[data-webui-pending],[data-webui-error]');
      if (!owner || this.owners.has(owner)) this.enable(ids);
      else if (owner.localName !== 'webui-route') {
        this.enable(ids, this.boundary ??= new Set());
        return; // A removed boundary is never a keep-alive or shell consumer.
      }
      else {
        // A hidden keep-alive route can still mount a lazy child.
        for (const id of ids) {
          const link = source.byId.get(id);
          if (link && !this.active.has(link) && !this.boundary?.has(link)) apply(link, false);
        }
      }
      this.record(host, ids, owner ?? host.ownerDocument);
    };
  }

  dispose(): void {
    this.clearBoundary();
    document.removeEventListener('error', this.onError, true);
    this.source.record = this.record;
  }

  forget(route: Element): void {
    this.source.uses.delete(route);
  }

  clearBoundary(): void {
    if (!this.boundary) return;
    for (const link of this.boundary) if (!this.active.has(link)) apply(link, false);
    this.boundary = undefined;
  }

  enter(route: Element): void {
    this.owners.add(route);
    const ids = this.source.uses.get(route);
    if (ids) this.enable(ids);
  }

  private enable(ids: Iterable<string>, enabled = this.active): void {
    for (const id of ids) {
      const link = this.source.byId.get(id);
      if (link) {
        enabled.add(link);
        apply(link, true);
      }
    }
  }

  required(chain: readonly RouteChainEntry[], install: boolean, previous?: readonly RouteChainEntry[]): Set<HTMLLinkElement> {
    const { closures, resources } = this.source.catalog;
    const ids = new Set(closures.get(this.entry));
    const templates = (window.__webui as { templates?: Record<string, { sd?: unknown }> })?.templates;
    let reused = true;
    for (let i = 0; i < chain.length; i++) {
      const { component, path } = chain[i];
      if (!component) continue;
      const old = previous?.[i];
      reused &&= old?.component === component && old.path === path;
      const el = chain[i].el ?? (reused ? old?.el : undefined);
      if (templates?.[component]?.sd || (el && el.getRootNode() !== document)) break;
      const closure = closures.get(component);
      if (closure) for (const id of closure) ids.add(id);
      else ids.add(component); // A registered bundle may cover an omitted member closure.
    }
    if (install) {
      const ordered: string[] = [];
      for (const id of ids) {
        if (resources.has(id) || this.source.byId.has(id)) ordered.push(id);
        else {
          // A covering chunk may be registered but not installed in this CSS tree yet.
          for (const [chunk, resource] of resources) {
            if (resource.members?.includes(id)) { ordered.push(chunk); break; }
          }
        }
      }
      this.source.install(ordered);
    }
    for (const id of this.source.uses.get(document) ?? []) ids.add(id);
    for (const id of ids) {
      const members = resources.get(id)?.members;
      if (members) for (const member of members) ids.add(member);
    }
    const required = new Set<HTMLLinkElement>();
    for (const [id, link] of this.source.byId) {
      if (ids.has(id) || resources.get(id)?.members?.some(member => ids.has(member))) required.add(link);
    }
    return required;
  }

  activate(required: Set<HTMLLinkElement>, chain: readonly RouteChainEntry[]): void {
    const previous = this.active;
    this.active = required;
    this.owners.clear();
    // A shell mount during preparation may have added a permanent consumer.
    this.enable(this.source.uses.get(document) ?? []);
    for (const { el } of chain) if (el) this.enter(el);
    for (const link of previous) if (!required.has(link)) apply(link, false);
    for (const link of required) apply(link, true);
  }

  wait(links: ReadonlySet<HTMLLinkElement>, signal?: AbortSignal): Promise<void> | undefined {
    let pending: Set<HTMLLinkElement> | undefined;
    for (const link of links) {
      if (link.disabled && !link.sheet) {
        link.media = 'not all';
        link.disabled = false;
      }
      if (!link.sheet && !this.failed.has(link)) (pending ??= new Set()).add(link);
    }
    if (!pending || signal?.aborted) return;
    const waiting = pending;
    return new Promise(resolve => {
      const listeners = new AbortController();
      const options = { signal: listeners.signal };
      const finish = (): void => {
        clearTimeout(timer);
        listeners.abort();
        resolve();
      };
      const settled = (event: Event): void => {
        waiting.delete(event.currentTarget as HTMLLinkElement);
        if (!waiting.size) finish();
      };
      // The deadline releases this navigation, not the next navigation to the same URL.
      const timer = setTimeout(finish, 3_000);
      signal?.addEventListener('abort', finish, options);
      for (const link of waiting) {
        link.addEventListener('load', settled, options);
        link.addEventListener('error', settled, options);
      }
    });
  }
}

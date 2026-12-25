// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  enqueueRender,
  finishRender,
  flushRender,
  RENDER,
} from './render-scheduler.js';
import {
  associateRenderTask,
  blockRenderWork,
  cancelRenderTask,
  destroyRenderWork,
  enterRenderTask,
  finishRenderTask,
  finishRenderWork,
  hasRenderWork,
  invokeRenderCallback,
  inScope,
  leaveRenderTask,
  MOUNT_WORK,
  observingRender,
  queueRenderTask,
  queueRenderWork,
  renderWork,
  startRenderTask,
  STYLE_WORK,
  unblockRenderWork,
  UPDATE_WORK,
  whenRendered,
} from './render-completion.js';

const enterRenderWork = (element: Element) => renderWork?.n(element);
const leaveRenderWork = (element: Element, previous: ReturnType<typeof enterRenderWork>) =>
  renderWork?.l(element, previous);
const failRenderWork = (element: Element, error: unknown) => renderWork?.x(element, error);
const disconnectRenderWork = (element: Element) => renderWork?.c(element);
const expectRenderRemoval = (node: Node, end?: Node | null) => renderWork?.m(node, end);
const finishRenderRemoval = (previous: unknown) => renderWork?.u(previous);

Object.defineProperty(globalThis, 'HTMLElement', {
  value: class {},
  configurable: true,
});

class Host extends HTMLElement {
  override readonly nodeType: number = 1;
  parent: Host | null = null;
  connected = true;
  override get parentElement(): Host | null { return this.parent; }
  override get parentNode(): ParentNode | null { return this.parent; }
  override get assignedSlot(): HTMLSlotElement | null { return null; }
  override get localName(): string { return 'test-render'; }
  override get isConnected(): boolean { return this.connected; }
  override getRootNode(): Node { return this; }
  override contains(other: Node | null): boolean { return other === this; }
}

function finish(host: Host, kind = UPDATE_WORK): void {
  const previous = enterRenderWork(host);
  finishRenderWork(host, kind);
  leaveRenderWork(host, previous);
}

async function assertAbandoned(waiting: Promise<void>): Promise<void> {
  let outcome = 'pending';
  void waiting.then(() => { outcome = 'fulfilled'; }, () => { outcome = 'rejected'; });
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(outcome, 'pending', 'cancellation must neither resume nor reject the caller');
}

test('a native render-root containment proof avoids repeated parent reads', () => {
  const root = new Host();
  class Child extends Host {
    override get parentNode(): ParentNode {
      throw new Error('an already proven lineage should not be walked again');
    }
  }
  const child = new Child();
  let probes = 0;
  const renderRoot = {
    contains(node: Node | null): boolean {
      probes++;
      return node === child;
    },
  };
  Object.defineProperty(root, 'shadowRoot', { value: renderRoot });
  assert.equal(inScope(child, root), true);
  assert.equal(probes, 1);
});

test('one observation captures the render-root hint once without caching child ownership', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  let reads = 0;
  Object.defineProperty(root, 'shadowRoot', { get() { reads++; return null; } });
  queueRenderWork(child, UPDATE_WORK);
  const waiting = whenRendered(root);
  const cancelled = assertAbandoned(waiting);
  await Promise.resolve();
  child.parent = null;
  finish(child);
  await cancelled;
  assert.equal(reads, 1, 'enrollment, entry and detach share only the root hint');
  child.parent = root;
  queueRenderWork(child, UPDATE_WORK);
  const next = whenRendered(root);
  finish(child);
  await next;
  assert.equal(reads, 2, 'a new observation captures its own root');
});

test('render-root discovery failure rejects without retaining an observer', async () => {
  const root = new Host();
  const failure = new Error('root lookup failed');
  Object.defineProperty(root, 'shadowRoot', { get() { throw failure; } });
  await assert.rejects(whenRendered(root), error => error === failure);
  assert.equal(observingRender, false);
});

async function collectAfterTurn(): Promise<void> {
  const { setFlagsFromString } = await import('node:v8');
  const { runInNewContext } = await import('node:vm');
  setFlagsFromString('--expose-gc');
  const gc = runInNewContext('gc') as () => void;
  await new Promise(resolve => setTimeout(resolve, 0));
  gc();
}

test('idle completion is asynchronous and rejects an unavailable root', async () => {
  const root = new Host();
  let complete = false;
  const waiting = whenRendered(root).then(() => { complete = true; });
  assert.equal(complete, false);
  await waiting;
  assert.equal(complete, true);
  await assert.rejects(whenRendered(root, 'hydration is deferred'), { name: 'InvalidStateError' });
});

test('a wait opened before work survives overlapping same-root gates', async () => {
  const root = new Host();
  let settled = false;
  const waiting = whenRendered(root).then(() => { settled = true; });
  queueRenderWork(root, MOUNT_WORK);
  queueRenderWork(root, STYLE_WORK);
  finishRenderWork(root, MOUNT_WORK);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(settled, false);
  finishRenderWork(root, STYLE_WORK);
  await waiting;
});

test('captures already-pending descendants but not unrelated work', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  const unrelated = new Host();
  queueRenderWork(child, UPDATE_WORK);
  queueRenderWork(unrelated, UPDATE_WORK);
  const waiting = whenRendered(root);
  finish(child);
  await waiting;
  destroyRenderWork(unrelated);
});

test('captures descendants through a foreign-realm shadow root', async () => {
  const root = new Host();
  class ForeignShadowRoot extends Host {
    override readonly nodeType = 11;
    readonly host = root;
  }
  const shadow = new ForeignShadowRoot();
  class ForeignShadowChild extends Host {
    override get parentNode(): ParentNode { return shadow; }
    override getRootNode(): Node {
      return shadow;
    }
  }
  const child = new ForeignShadowChild();
  queueRenderWork(child, UPDATE_WORK);
  try {
    let completed = false;
    const waiting = whenRendered(root).then(() => { completed = true; });
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(completed, false);
    finish(child);
    await waiting;
    assert.equal(completed, true);
  } finally {
    destroyRenderWork(child);
  }
});

test('enrollment includes the setter trailing a Changed callback', async () => {
  const root = new Host();
  const waiting = whenRendered(root);
  queueRenderWork(root, UPDATE_WORK);
  await Promise.resolve();
  let complete = false;
  void waiting.then(() => { complete = true; });
  await Promise.resolve();
  assert.equal(complete, false);
  finish(root);
  await waiting;
});

test('captures reentrant descendant work after enrollment closes', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  queueRenderWork(root, UPDATE_WORK);
  const waiting = whenRendered(root);
  await Promise.resolve();
  const previous = enterRenderWork(root);
  queueRenderWork(child, UPDATE_WORK);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  let complete = false;
  void waiting.then(() => { complete = true; });
  await Promise.resolve();
  assert.equal(complete, false);
  finish(child);
  await waiting;
});

test('later independent work does not extend the captured batch', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  queueRenderWork(root, UPDATE_WORK);
  const waiting = whenRendered(root);
  await Promise.resolve();
  queueRenderWork(child, UPDATE_WORK);
  finish(root);
  await waiting;
  destroyRenderWork(child);
});

test('a started mount carries its boundary to further descendant updates', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  queueRenderWork(root, MOUNT_WORK);
  const waiting = whenRendered(root);
  await Promise.resolve();
  const previous = enterRenderWork(root);
  queueRenderWork(child, UPDATE_WORK);
  finishRenderWork(root, MOUNT_WORK);
  leaveRenderWork(root, previous);
  finish(child);
  await waiting;
});

test('blocked pre-call work rejects without permanently poisoning readiness', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  blockRenderWork(child, 'the component definition has not loaded');
  await assert.rejects(whenRendered(root), { name: 'InvalidStateError' });
  unblockRenderWork(child);
  await whenRendered(root);
});

test('render failures reject overlapping waiters with the original error', async () => {
  const root = new Host();
  queueRenderWork(root, UPDATE_WORK);
  const first = whenRendered(root);
  const second = whenRendered(root);
  const error = new Error('render failed');
  const firstRejected = assert.rejects(first, value => value === error);
  const secondRejected = assert.rejects(second, value => value === error);
  failRenderWork(root, error);
  finish(root);
  await Promise.all([firstRejected, secondRejected]);
  await whenRendered(root);
});

test('disconnecting the root abandons overlapping waits without resuming them on reconnect', async () => {
  const root = new Host();
  queueRenderWork(root, UPDATE_WORK);
  let resumed = 0;
  let rejected = 0;
  for (let i = 0; i < 2; i++) {
    void whenRendered(root).then(() => { resumed++; }, () => { rejected++; });
  }
  root.connected = false;
  disconnectRenderWork(root);
  destroyRenderWork(root);
  assert.equal(observingRender, false);
  root.connected = true;
  queueRenderWork(root, UPDATE_WORK);
  const next = whenRendered(root);
  finish(root);
  await next;
  assert.equal(resumed, 0);
  assert.equal(rejected, 0);
});

test('a disconnected call is abandoned rather than rejecting or waiting for reconnect', async () => {
  const root = new Host();
  root.connected = false;
  let settled = false;
  void whenRendered(root, 'the component is disconnected').then(
    () => { settled = true; }, () => { settled = true; },
  );
  assert.equal(observingRender, false);
  root.connected = true;
  await whenRendered(root);
  assert.equal(settled, false);
});

test('root teardown releases pending descendant mounts and tasks from completion observation', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  queueRenderWork(child, MOUNT_WORK);
  const task = startRenderTask(child);
  let settled = false;
  void whenRendered(root).then(() => { settled = true; }, () => { settled = true; });
  root.connected = false;
  disconnectRenderWork(root);
  assert.equal(observingRender, false);
  destroyRenderWork(child);
  finishRenderTask(task, { value: new Error('obsolete load failed') });
  root.connected = true;
  await whenRendered(root);
  assert.equal(settled, false);
});

test('an original AbortError remains a failure rather than teardown cancellation', async () => {
  const root = new Host();
  const task = startRenderTask(root);
  const failure = new DOMException('resource request failed', 'AbortError');
  const rejected = assert.rejects(whenRendered(root), error => error === failure);
  finishRenderTask(task, { value: failure });
  await rejected;
});

test('disconnect after a real failure does not hide the failure', async () => {
  const root = new Host();
  queueRenderWork(root, UPDATE_WORK);
  const failure = new Error('render failed before teardown');
  const rejected = assert.rejects(whenRendered(root), error => error === failure);
  failRenderWork(root, failure);
  root.connected = false;
  disconnectRenderWork(root);
  destroyRenderWork(root);
  await rejected;
});

test('abandoned waits do not retain their roots or suspended async callers', async () => {
  function abandon(connected: boolean): [WeakRef<Host>, WeakRef<object>] {
    const root = new Host();
    root.connected = connected;
    const captured = {};
    void (async () => {
      await whenRendered(root);
      assert.fail(`obsolete caller resumed with ${String(captured)}`);
    })();
    root.connected = false;
    disconnectRenderWork(root);
    destroyRenderWork(root);
    return [new WeakRef(root), new WeakRef(captured)];
  }
  const references = [...abandon(true), ...abandon(false)];
  await collectAfterTurn();
  for (const reference of references) assert.equal(reference.deref(), undefined);
});

test('expected structural disposal retires captured descendant work', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  queueRenderWork(root, UPDATE_WORK);
  queueRenderWork(child, UPDATE_WORK);
  const waiting = whenRendered(root);
  await Promise.resolve();
  const previous = enterRenderWork(root);
  const previousRemoval = expectRenderRemoval(child);
  child.connected = false;
  disconnectRenderWork(child);
  destroyRenderWork(child);
  finishRenderRemoval(previousRemoval);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  await waiting;
});

test('nested execution does not complete work while its outer render still runs', async () => {
  const root = new Host();
  queueRenderWork(root, UPDATE_WORK);
  const waiting = whenRendered(root);
  await Promise.resolve();
  const outer = enterRenderWork(root);
  const inner = enterRenderWork(root);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, inner);
  let complete = false;
  void waiting.then(() => { complete = true; });
  await Promise.resolve();
  assert.equal(complete, false);
  leaveRenderWork(root, outer);
  await waiting;
});

test('deep synchronous reentrancy restores execution before settling overlapping scopes', async () => {
  const root = new Host();
  const hosts = Array.from({ length: 1024 }, () => {
    const host = new Host();
    host.parent = root;
    return host;
  });
  queueRenderWork(root, UPDATE_WORK);
  const outer = whenRendered(root);
  const previous = hosts.map(host => enterRenderWork(host));
  const inner = whenRendered(hosts[0]);
  for (let i = hosts.length - 1; i >= 0; i--) {
    finishRenderWork(hosts[i], UPDATE_WORK);
    leaveRenderWork(hosts[i], previous[i]);
  }
  await inner;
  finish(root);
  await outer;
  assert.equal(observingRender, false);
  await whenRendered(root);
});

test('nested work remains active after the first boundary fails', async () => {
  const root = new Host();
  queueRenderWork(root, UPDATE_WORK);
  const first = whenRendered(root);
  const error = new Error('render failed');
  const rejected = assert.rejects(first, value => value === error);
  await Promise.resolve();
  const outer = enterRenderWork(root);
  failRenderWork(root, error);
  const inner = enterRenderWork(root);
  let completed = false;
  const second = whenRendered(root).then(() => { completed = true; });
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, inner);
  await rejected;
  await Promise.resolve();
  assert.equal(completed, false);
  leaveRenderWork(root, outer);
  await second;
});

test('destroying executing work does not retain its replacement generation', async () => {
  const root = new Host();
  queueRenderWork(root, UPDATE_WORK);
  const first = whenRendered(root);
  let settled = false;
  void first.then(() => { settled = true; }, () => { settled = true; });
  await Promise.resolve();
  const outer = enterRenderWork(root);
  destroyRenderWork(root);
  queueRenderWork(root, UPDATE_WORK);
  const second = whenRendered(root);
  const inner = enterRenderWork(root);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, inner);
  await second;
  leaveRenderWork(root, outer);
  assert.equal(settled, false);
});

test('destruction during scope validation does not revive retired work', async () => {
  const root = new Host();
  class RemovedOnCheck extends Host {
    private removeOnRead = true;
    override get isConnected(): boolean {
      if (this.removeOnRead) {
        this.removeOnRead = false;
        destroyRenderWork(this);
      }
      return true;
    }
  }
  const child = new RemovedOnCheck();
  child.parent = root;
  queueRenderWork(child, UPDATE_WORK);
  const cancelled = assertAbandoned(whenRendered(root));
  const previous = enterRenderWork(child);
  leaveRenderWork(child, previous);
  await cancelled;
  const next = whenRendered(root);
  const settled = await Promise.race([
    next.then(() => true, () => false),
    new Promise<boolean>(resolve => { setTimeout(() => { resolve(false); }, 0); }),
  ]);
  if (!settled) destroyRenderWork(child);
  assert.equal(settled, true);
});

test('a throwing scope check releases its execution state', async () => {
  const root = new Host();
  const error = new Error('scope check failed');
  class ThrowsOnCheck extends Host {
    private throwOnRead = true;
    override get isConnected(): boolean {
      if (this.throwOnRead) {
        this.throwOnRead = false;
        throw error;
      }
      return true;
    }
  }
  const child = new ThrowsOnCheck();
  child.parent = root;
  queueRenderWork(child, UPDATE_WORK);
  let outcome: unknown;
  const first = whenRendered(root);
  void first.then(() => { outcome = 'resolved'; }, value => { outcome = value; });
  try {
    assert.throws(() => enterRenderWork(child), value => value === error);
    await Promise.resolve();
    assert.equal(outcome, error);
    finishRenderWork(child, UPDATE_WORK);
    queueRenderWork(child, UPDATE_WORK);
    const next = whenRendered(root);
    finish(child);
    const settled = await Promise.race([
      next.then(() => true, () => false),
      new Promise<boolean>(resolve => { setTimeout(() => { resolve(false); }, 0); }),
    ]);
    assert.equal(settled, true);
  } finally {
    disconnectRenderWork(root);
    destroyRenderWork(child);
  }
});

test('a throwing discovery releases the completion observer', async () => {
  const root = new Host();
  const error = new Error('discovery failed');
  class ThrowsOnParent extends Host {
    private throwOnRead = true;
    override get parentNode(): ParentNode | null {
      if (this.throwOnRead) {
        this.throwOnRead = false;
        throw error;
      }
      return this.parent;
    }
  }
  const child = new ThrowsOnParent();
  child.parent = root;
  queueRenderWork(child, UPDATE_WORK);
  try {
    await assert.rejects(whenRendered(root), value => value === error);
    assert.equal(observingRender, false);
  } finally {
    disconnectRenderWork(root);
    destroyRenderWork(child);
  }
});

test('completed work leaves no per-element tracking properties', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  const symbols = Object.getOwnPropertySymbols(child);
  queueRenderWork(child, UPDATE_WORK);
  const waiting = whenRendered(root);
  const previous = enterRenderWork(child);
  finishRenderWork(child, UPDATE_WORK);
  leaveRenderWork(child, previous);
  await waiting;
  assert.deepEqual(Object.getOwnPropertySymbols(child), symbols);
});

test('blocked staged targets are checked after a captured render inserts them', async () => {
  const root = new Host();
  const child = new Host();
  queueRenderWork(root, UPDATE_WORK);
  const waiting = whenRendered(root);
  const rejected = assert.rejects(waiting, { name: 'InvalidStateError' });
  await Promise.resolve();
  const previous = enterRenderWork(root);
  blockRenderWork(child, 'the component definition has not loaded');
  child.parent = root;
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  await rejected;
  unblockRenderWork(child);
});

test('reparenting abandons a captured job instead of reporting success or failure', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  queueRenderWork(child, UPDATE_WORK);
  const waiting = whenRendered(root);
  const cancelled = assertAbandoned(waiting);
  await Promise.resolve();
  child.parent = null;
  finish(child);
  await cancelled;
});

test('a later generation is not retained by a settled request', async () => {
  const root = new Host();
  queueRenderWork(root, UPDATE_WORK);
  const first = whenRendered(root);
  finish(root);
  await first;
  queueRenderWork(root, UPDATE_WORK);
  const second = whenRendered(root);
  let complete = false;
  void second.then(() => { complete = true; });
  await Promise.resolve();
  assert.equal(complete, false);
  finish(root);
  await second;
});

test('a callback opening the first boundary still reports its thrown error', async () => {
  const root = new Host();
  const error = new Error('callback failed');
  let waiting: Promise<void> | undefined;
  assert.throws(() => invokeRenderCallback(root, () => {
    waiting = whenRendered(root);
    throw error;
  }, undefined, undefined), error);
  assert.ok(waiting);
  await assert.rejects(waiting, error);
});

test('author removal of a sibling is not mistaken for structural disposal', async () => {
  const root = new Host();
  const removed = new Host();
  const sibling = new Host();
  removed.parent = root;
  sibling.parent = root;
  queueRenderWork(root, UPDATE_WORK);
  queueRenderWork(sibling, UPDATE_WORK);
  const waiting = whenRendered(root);
  const cancelled = assertAbandoned(waiting);
  await Promise.resolve();
  const previous = enterRenderWork(root);
  const previousRemoval = expectRenderRemoval(removed);
  sibling.parent = null;
  sibling.connected = false;
  disconnectRenderWork(sibling);
  destroyRenderWork(sibling);
  finishRenderRemoval(previousRemoval);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  await cancelled;
});

test('a later independent blocker does not replace a retired staged generation', async () => {
  const root = new Host();
  const child = new Host();
  queueRenderWork(root, MOUNT_WORK | UPDATE_WORK);
  const waiting = whenRendered(root);
  await Promise.resolve();
  const previous = enterRenderWork(root);
  blockRenderWork(child, 'the component definition has not loaded');
  unblockRenderWork(child);
  child.parent = root;
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  blockRenderWork(child, 'a later independent write is deferred');
  finish(root, MOUNT_WORK);
  try {
    await waiting;
  } finally {
    unblockRenderWork(child);
  }
});

test('finishing a middle pending job preserves discovery of remaining jobs', async () => {
  const root = new Host();
  const children = [new Host(), new Host(), new Host()];
  for (const child of children) {
    child.parent = root;
    queueRenderWork(child, UPDATE_WORK);
  }
  finish(children[1]);
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  finish(children[0]);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finish(children[2]);
  await waiting;
});

test('overlapping failure does not release another boundary sharing its remaining jobs', async () => {
  const root = new Host();
  const failed = new Host();
  const child = new Host();
  const leaf = new Host();
  failed.parent = root;
  child.parent = root;
  leaf.parent = child;
  for (const target of [failed, child, leaf]) queueRenderWork(target, UPDATE_WORK);
  const outer = whenRendered(root);
  let completed = false;
  const inner = whenRendered(child).then(() => { completed = true; });
  const error = new Error('one branch failed');
  const rejected = assert.rejects(outer, value => value === error);
  failRenderWork(failed, error);
  finish(failed);
  finish(child);
  await rejected;
  assert.equal(completed, false);
  finish(leaf);
  await inner;
  await whenRendered(root);
});

test('an update cannot retire a still-pending mount on the same component', async () => {
  const root = new Host();
  queueRenderWork(root, MOUNT_WORK);
  queueRenderWork(root, UPDATE_WORK);
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  finish(root);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finish(root, MOUNT_WORK);
  await waiting;
});

test('independent lazy work on one descendant is tracked per activation', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  const first = startRenderTask(child);
  const second = startRenderTask(child);
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  finishRenderTask(first);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finishRenderTask(second);
  await waiting;
});

test('retiring one host task group does not capture its later independent work', async () => {
  const root = new Host();
  const firstHost = new Host();
  const secondHost = new Host();
  firstHost.parent = root;
  secondHost.parent = root;
  const first = startRenderTask(firstHost);
  const other = startRenderTask(secondHost);
  const sibling = startRenderTask(firstHost);
  const waiting = whenRendered(root);
  await Promise.resolve();
  finishRenderTask(first);
  finishRenderTask(sibling);
  queueRenderTask(first);
  finishRenderTask(other);
  await waiting;

  let completed = false;
  const later = whenRendered(root).then(() => { completed = true; });
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finishRenderTask(first);
  await later;
});

test('retired task groups do not retain their hosts', async () => {
  function retiredHost(): WeakRef<Host> {
    const host = new Host();
    const first = startRenderTask(host);
    const second = startRenderTask(host);
    finishRenderTask(first);
    finishRenderTask(second);
    return new WeakRef(host);
  }
  const host = retiredHost();
  await collectAfterTurn();
  assert.equal(host.deref(), undefined);
});

test('ordinary completion allocates only its collectible membership index', async () => {
  await collectAfterTurn();
  const original = globalThis.WeakMap;
  const indexes: WeakRef<object>[] = [];
  const root = new Host();
  try {
    globalThis.WeakMap = new Proxy(original, {
      construct(target, args) {
        const index = Reflect.construct(target, args) as WeakMap<object, unknown>;
        indexes.push(new WeakRef(index));
        return index;
      },
    });
    queueRenderWork(root, UPDATE_WORK);
    assert.equal(indexes.length, 0, 'ordinary work needs no observation indexes');
    const waiting = whenRendered(root);
    assert.equal(indexes.length, 1, 'execution and absent expected removals need no per-element index');
    finish(root);
    await waiting;
  } finally {
    globalThis.WeakMap = original;
  }
  await collectAfterTurn();
  for (const index of indexes) assert.equal(index.deref(), undefined);
  queueRenderWork(root, UPDATE_WORK);
  const next = whenRendered(root);
  finish(root);
  await next;
  assert.equal(observingRender, false);
});

test('collecting idle observers preserves independently pending mounts and lazy work', async () => {
  const unrelated = new Host();
  const root = new Host();
  queueRenderWork(root, MOUNT_WORK);
  const task = startRenderTask(root);
  await whenRendered(unrelated);
  await collectAfterTurn();
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  finish(root, MOUNT_WORK);
  await Promise.resolve();
  assert.equal(completed, false);
  finishRenderTask(task);
  await waiting;
  assert.equal(completed, true);
});

test('a completed task can be queued again for a later boundary', async () => {
  const root = new Host();
  const task = startRenderTask(root);
  const first = whenRendered(root);
  finishRenderTask(task);
  await first;
  queueRenderTask(task);
  let completed = false;
  const second = whenRendered(root).then(() => { completed = true; });
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finishRenderTask(task);
  await second;
});

test('a mount and a lazy activation on the same host complete independently', async () => {
  const root = new Host();
  queueRenderWork(root, MOUNT_WORK);
  const task = startRenderTask(root);
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  finishRenderTask(task);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finish(root, MOUNT_WORK);
  await waiting;
});

test('a later independent activation does not extend an existing completion', async () => {
  const root = new Host();
  const first = startRenderTask(root);
  const waiting = whenRendered(root);
  await Promise.resolve();
  const later = startRenderTask(root);
  finishRenderTask(first);
  await waiting;
  finishRenderTask(later);
});

test('a captured activation carries its boundary to nested asynchronous work', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  const first = startRenderTask(root);
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  await Promise.resolve();
  const previous = enterRenderTask(first);
  const nested = startRenderTask(child);
  leaveRenderTask(previous);
  finishRenderTask(first);
  await Promise.resolve();
  assert.equal(completed, false);
  finishRenderTask(nested);
  await waiting;
});

test('a lazy task can associate an asynchronously mounted descendant', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  const task = startRenderTask(root);
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  await Promise.resolve();
  assert.equal(associateRenderTask(task, child), true);
  const previous = enterRenderWork(child);
  queueRenderWork(child, MOUNT_WORK);
  leaveRenderWork(child, previous);
  finishRenderTask(task);
  await Promise.resolve();
  assert.equal(completed, false);
  finish(child, MOUNT_WORK);
  await waiting;
});

test('lazy work defers readiness errors only until that work finishes', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  const first = startRenderTask(root);
  blockRenderWork(child, 'the component definition has not loaded');
  const waiting = whenRendered(root);
  unblockRenderWork(child);
  finishRenderTask(first);
  await waiting;

  const second = startRenderTask(root);
  blockRenderWork(child, 'the component definition has not loaded');
  const rejected = assert.rejects(whenRendered(root), { name: 'InvalidStateError' });
  finishRenderTask(second);
  await rejected;
  unblockRenderWork(child);
});

test('lazy task failures reject overlapping boundaries with their original error', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  const task = startRenderTask(child);
  const first = whenRendered(root);
  const second = whenRendered(child);
  const error = new Error('lazy load failed');
  const rejectedFirst = assert.rejects(first, value => value === error);
  const rejectedSecond = assert.rejects(second, value => value === error);
  finishRenderTask(task, { value: error });
  await Promise.all([rejectedFirst, rejectedSecond]);
});

test('expected removal retires lazy work and a late old task cannot finish its replacement', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  queueRenderWork(root, UPDATE_WORK);
  const old = startRenderTask(child);
  const waiting = whenRendered(root);
  await Promise.resolve();
  const previous = enterRenderWork(root);
  const previousRemoval = expectRenderRemoval(child);
  child.connected = false;
  disconnectRenderWork(child);
  destroyRenderWork(child);
  finishRenderRemoval(previousRemoval);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  await waiting;

  child.connected = true;
  const replacement = startRenderTask(child);
  let completed = false;
  const next = whenRendered(root).then(() => { completed = true; });
  finishRenderTask(old);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finishRenderTask(replacement);
  await next;
});

test('expected removal preserves other work sharing its completion observer', async () => {
  const root = new Host();
  const removed = new Host();
  const retained = new Host();
  const descendant = new Host();
  removed.parent = root;
  retained.parent = root;
  descendant.parent = retained;
  queueRenderWork(root, UPDATE_WORK);
  queueRenderWork(retained, UPDATE_WORK);
  const old = startRenderTask(removed);
  const active = startRenderTask(retained);
  const waiting = whenRendered(root);
  await Promise.resolve();
  const previous = enterRenderWork(root);
  const previousRemoval = expectRenderRemoval(removed);
  removed.connected = false;
  disconnectRenderWork(removed);
  destroyRenderWork(removed);
  finishRenderRemoval(previousRemoval);
  assert.equal(associateRenderTask(active, descendant), true);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  finish(retained);
  finish(descendant);
  let completed = false;
  void waiting.then(() => { completed = true; });
  await Promise.resolve();
  assert.equal(completed, false);
  finishRenderTask(active);
  finishRenderTask(old);
  await waiting;
});

test('expected removal retires only the boundary that caused it', async () => {
  const root = new Host();
  const inner = new Host();
  const removed = new Host();
  inner.parent = root;
  removed.parent = inner;
  queueRenderWork(root, UPDATE_WORK);
  const task = startRenderTask(removed);
  const outer = whenRendered(root);
  const innerCancelled = assertAbandoned(whenRendered(inner));
  await Promise.resolve();
  const previous = enterRenderWork(root);
  const previousRemoval = expectRenderRemoval(removed);
  removed.connected = false;
  disconnectRenderWork(removed);
  destroyRenderWork(removed);
  finishRenderRemoval(previousRemoval);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  await Promise.all([outer, innerCancelled]);
  finishRenderTask(task);
});

test('lazy task removal or movement abandons the captured completion', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  const first = startRenderTask(child);
  const removed = assertAbandoned(whenRendered(root));
  child.connected = false;
  disconnectRenderWork(child);
  destroyRenderWork(child);
  await removed;
  finishRenderTask(first);

  child.connected = true;
  const second = startRenderTask(child);
  const moved = assertAbandoned(whenRendered(root));
  child.parent = null;
  const previous = enterRenderTask(second);
  leaveRenderTask(previous);
  finishRenderTask(second);
  await moved;
  cancelRenderTask(second);
});

test('style work completes independently of mount/update work and clears on destroy', async () => {
  const root = new Host();
  queueRenderWork(root, STYLE_WORK);
  queueRenderWork(root, MOUNT_WORK);
  queueRenderWork(root, UPDATE_WORK);
  assert.equal(hasRenderWork(root, STYLE_WORK), true);
  let completed = false;
  const waiting = whenRendered(root).then(() => { completed = true; });
  finish(root, UPDATE_WORK);
  finish(root, MOUNT_WORK);
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(completed, false);
  finish(root, STYLE_WORK);
  await waiting;
  assert.equal(completed, true);
  assert.equal(hasRenderWork(root, STYLE_WORK), false);

  queueRenderWork(root, STYLE_WORK);
  assert.equal(hasRenderWork(root, STYLE_WORK), true);
  destroyRenderWork(root);
  assert.equal(hasRenderWork(root, STYLE_WORK), false);
});

test('blockers resolved synchronously while enrollment is open do not reject, and remaining blockers still reject without waiting for mounts', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;

  // Pre-existing blocker unblocked synchronously in the same turn (e.g. ancestor barrier release).
  blockRenderWork(child, 'hydration is deferred');
  const resolvedPreBlocked = whenRendered(root);
  unblockRenderWork(child);
  await resolvedPreBlocked;

  // Blocker raised during opening and unblocked synchronously in the same turn.
  const resolvedRaisedDuringOpen = whenRendered(root);
  blockRenderWork(child, 'hydration is deferred');
  unblockRenderWork(child);
  await resolvedRaisedDuringOpen;

  // Blocker that stays blocked after opening closes rejects without waiting for MOUNT_WORK.
  queueRenderWork(root, MOUNT_WORK);
  blockRenderWork(child, 'hydration is deferred');
  try {
    await assert.rejects(whenRendered(root), { name: 'InvalidStateError' });
  } finally {
    unblockRenderWork(child);
    destroyRenderWork(root);
  }
});

test('guarded callback runs on completion, returns its value, and skips when disconnected', async () => {
  const root = new Host();
  let calls = 0;
  const idle = whenRendered(root, undefined, () => {
    calls++;
    return 'ready';
  });
  assert.equal(calls, 0);
  assert.equal(await idle, 'ready');
  assert.equal(calls, 1);

  queueRenderWork(root, UPDATE_WORK);
  const asyncResult = whenRendered(root, undefined, async () => {
    calls++;
    return Promise.resolve(42);
  });
  finish(root);
  assert.equal(await asyncResult, 42);
  assert.equal(calls, 2);

  await assert.rejects(
    whenRendered(root, 'hydration is deferred', () => { calls++; return true; }),
    { name: 'InvalidStateError' },
  );
  await assert.rejects(
    whenRendered(root, undefined, 123 as unknown as () => void),
    { name: 'TypeError' },
  );
  assert.equal(calls, 2);

  root.connected = false;
  const disconnected = whenRendered(root, 'the component has not mounted', () => {
    calls++;
    return true;
  });
  assert.equal(observingRender, false);
  root.connected = true;
  assert.equal(await disconnected, undefined);
  assert.equal(calls, 2);
});

test('guarded callback skips on disconnect, destruction, and post-settlement microtask race', async () => {
  const root = new Host();
  let calls = 0;
  let plainSettled = false;
  queueRenderWork(root, UPDATE_WORK);
  void whenRendered(root).then(() => { plainSettled = true; }, () => { plainSettled = true; });
  const first = whenRendered(root, undefined, () => { calls++; return 1; });
  const second = whenRendered(root, undefined, () => { calls++; return 2; });
  root.connected = false;
  disconnectRenderWork(root);
  destroyRenderWork(root);
  assert.equal(observingRender, false);
  assert.deepEqual(await Promise.all([first, second]), [undefined, undefined]);
  assert.equal(calls, 0);

  // Disconnect before opening microtask
  root.connected = true;
  const beforeOpening = whenRendered(root, undefined, () => { calls++; return true; });
  root.connected = false;
  disconnectRenderWork(root);
  assert.equal(await beforeOpening, undefined);
  assert.equal(calls, 0);

  // Post-settlement microtask disconnect + same-turn reconnect before callback delivery
  root.connected = true;
  const raced = whenRendered(root, undefined, () => { calls++; return true; });
  queueMicrotask(() => {
    root.connected = false;
    disconnectRenderWork(root);
    root.connected = true;
  });
  assert.equal(await raced, undefined);
  assert.equal(calls, 0);

  // First callback removing root prevents second callback from running
  const cb1 = whenRendered(root, undefined, () => {
    calls++;
    root.connected = false;
    disconnectRenderWork(root);
    return 'first';
  });
  const cb2 = whenRendered(root, undefined, () => {
    calls++;
    return 'second';
  });
  assert.deepEqual(await Promise.all([cb1, cb2]), ['first', undefined]);
  assert.equal(calls, 1);

  root.connected = true;
  queueRenderWork(root, UPDATE_WORK);
  const afterReconnect = whenRendered(root, undefined, () => { calls++; return 'ok'; });
  finish(root);
  assert.equal(await afterReconnect, 'ok');
  assert.equal(calls, 2);
  assert.equal(plainSettled, false);
});

test('guarded callback skips on lost descendant work and runs on expected structural disposal', async () => {
  const root = new Host();
  const child = new Host();
  child.parent = root;
  let calls = 0;

  queueRenderWork(child, UPDATE_WORK);
  const reparented = whenRendered(root, undefined, () => { calls++; return true; });
  await Promise.resolve();
  child.parent = null;
  finish(child);
  assert.equal(await reparented, undefined);
  assert.equal(calls, 0);

  child.parent = root;
  const task = startRenderTask(child);
  const cancelledTask = whenRendered(root, undefined, () => { calls++; return true; });
  cancelRenderTask(task);
  assert.equal(await cancelledTask, undefined);
  assert.equal(calls, 0);

  queueRenderWork(root, UPDATE_WORK);
  queueRenderWork(child, UPDATE_WORK);
  const disposed = whenRendered(root, undefined, () => { calls++; return true; });
  await Promise.resolve();
  const previous = enterRenderWork(root);
  const previousRemoval = expectRenderRemoval(child);
  child.connected = false;
  disconnectRenderWork(child);
  destroyRenderWork(child);
  finishRenderRemoval(previousRemoval);
  finishRenderWork(root, UPDATE_WORK);
  leaveRenderWork(root, previous);
  assert.equal(await disposed, true);
  assert.equal(calls, 1);
});

test('guarded callback preserves genuine render failures and propagates callback errors', async () => {
  const root = new Host();
  let calls = 0;
  const task = startRenderTask(root);
  const abortFailure = new DOMException('resource request failed', 'AbortError');
  const aborted = assert.rejects(
    whenRendered(root, undefined, () => { calls++; return true; }),
    error => error === abortFailure,
  );
  finishRenderTask(task, { value: abortFailure });
  await aborted;

  queueRenderWork(root, UPDATE_WORK);
  const renderFailure = new Error('render failed before teardown');
  const failed = assert.rejects(
    whenRendered(root, undefined, () => { calls++; return true; }),
    error => error === renderFailure,
  );
  failRenderWork(root, renderFailure);
  root.connected = false;
  disconnectRenderWork(root);
  destroyRenderWork(root);
  await failed;
  assert.equal(calls, 0);

  root.connected = true;
  const callbackError = new Error('callback threw');
  await assert.rejects(
    whenRendered(root, undefined, () => { throw callbackError; }),
    error => error === callbackError,
  );
});

test('guarded callback releases roots and closures for garbage collection', async () => {
  async function run(cancel: boolean): Promise<[WeakRef<Host>, WeakRef<object>, boolean | undefined]> {
    const root = new Host();
    const captured = {};
    queueRenderWork(root, UPDATE_WORK);
    const waiting = whenRendered(root, undefined, () => Boolean(captured));
    if (cancel) {
      root.connected = false;
      disconnectRenderWork(root);
      destroyRenderWork(root);
    } else {
      finish(root);
    }
    const result = await waiting;
    return [new WeakRef(root), new WeakRef(captured), result];
  }
  const [cancelledRoot, cancelledCaptured, cancelledResult] = await run(true);
  const [doneRoot, doneCaptured, doneResult] = await run(false);
  assert.equal(cancelledResult, undefined);
  assert.equal(doneResult, true);
  await collectAfterTurn();
  assert.equal(cancelledRoot.deref(), undefined);
  assert.equal(cancelledCaptured.deref(), undefined);
  assert.equal(doneRoot.deref(), undefined);
  assert.equal(doneCaptured.deref(), undefined);
});

test('400 concurrent sibling waits scale in O(depth) without quadratic contains scans', async () => {
  let parentReads = 0;
  let containsCalls = 0;
  class CountedHost extends Host {
    override get parentNode(): ParentNode | null {
      parentReads++;
      return this.parent;
    }
    override contains(other: Node | null): boolean {
      containsCalls++;
      return other === this;
    }
  }

  // Build a depth-10 ancestor chain above 400 sibling items, each with 2 leaves.
  let top: CountedHost = new CountedHost();
  for (let d = 0; d < 9; d++) {
    const next = new CountedHost();
    next.parent = top;
    top = next;
  }
  const container = top;

  const items: CountedHost[] = [];
  const leaves: CountedHost[] = [];
  const waits: Promise<number | undefined>[] = [];

  for (let i = 0; i < 400; i++) {
    const item = new CountedHost();
    item.parent = container;
    const leafA = new CountedHost();
    leafA.parent = item;
    const leafB = new CountedHost();
    leafB.parent = item;
    items.push(item);
    leaves.push(leafA, leafB);

    const prev = enterRenderWork(item);
    queueRenderWork(item, UPDATE_WORK);
    queueRenderWork(leafA, UPDATE_WORK);
    queueRenderWork(leafB, UPDATE_WORK);
    waits.push(whenRendered(item, undefined, () => i));
    leaveRenderWork(item, prev);
  }

  // Enrollment of 400 items + 800 leaves across 400 open sibling waits must avoid
  // quadratic negative `contains()` scans (at most the W=1 first wait's own leaves)
  // and keep parent walks O((W + M) * depth) (~15k, never >50k).
  try {
    assert.ok(containsCalls <= 10, `expected <=10 contains calls, saw ${containsCalls}`);
    assert.ok(parentReads < 50_000, `expected O(depth) parent reads, saw ${parentReads}`);
  } finally {
    for (const item of items) finish(item);
    for (const leaf of leaves) finish(leaf);
  }

  const results = await Promise.all(waits);
  assert.equal(results.length, 400);
  assert.equal(results[0], 0);
  assert.equal(results[399], 399);
  assert.equal(observingRender, false);
});

test('overlapping same-root and nested ancestor waits enroll in one walk and settle independently', async () => {
  const shell = new Host();
  const section = new Host();
  const itemA = new Host();
  const itemB = new Host();
  section.parent = shell;
  itemA.parent = section;
  itemB.parent = section;

  const shellWait = whenRendered(shell, undefined, () => 'shell');
  const sectionWait1 = whenRendered(section, undefined, () => 'section-1');
  const sectionWait2 = whenRendered(section, undefined, () => 'section-2');
  const itemAWait = whenRendered(itemA, undefined, () => 'item-a');

  queueRenderWork(itemA, UPDATE_WORK);
  queueRenderWork(itemB, UPDATE_WORK);

  finish(itemA);
  assert.equal(await itemAWait, 'item-a');

  let sectionDone = false;
  void sectionWait1.then(() => { sectionDone = true; });
  await Promise.resolve();
  assert.equal(sectionDone, false);

  finish(itemB);
  assert.deepEqual(await Promise.all([sectionWait1, sectionWait2, shellWait]), [
    'section-1',
    'section-2',
    'shell',
  ]);
  assert.equal(observingRender, false);
});

test('synchronous connected DOM moves preserve own waits and prune out-of-scope ancestor tasks', async () => {
  const parentA = new Host();
  const parentB = new Host();
  const child = new Host();
  child.parent = parentA;

  // 1. Synchronous move within the same ancestor scope (e.g. <for> insertBefore fallback):
  // `[CEReactions]` runs disconnectedCallback after insertion (`child.connected === true`).
  queueRenderWork(child, UPDATE_WORK);
  const parentWait1 = whenRendered(parentA, undefined, () => 'parent-ok');
  const childPlain1 = whenRendered(child);
  const childCb1 = whenRendered(child, undefined, () => 'child-ok');

  disconnectRenderWork(child); // child.connected is still true inside parentA
  finish(child);
  await childPlain1;
  assert.deepEqual(await Promise.all([parentWait1, childCb1]), ['parent-ok', 'child-ok']);

  // 2. Synchronous reparent out of `parentA` into `parentB` while holding only an open RenderTask:
  // `parentA`'s wait must abandon immediately, while `child`'s own wait survives!
  const task = startRenderTask(child);
  const parentAbandoned = assertAbandoned(whenRendered(parentA));
  const parentCbSkipped = whenRendered(parentA, undefined, () => 'should-skip');
  const childSurvived = whenRendered(child, undefined, () => 'survived-reparent');

  child.parent = parentB; // now connected under parentB
  disconnectRenderWork(child);
  assert.equal(await parentCbSkipped, undefined);

  finishRenderTask(task);
  assert.equal(await childSurvived, 'survived-reparent');
  await parentAbandoned;
  assert.equal(observingRender, false);
});

test('same-turn slot reassignment updates rendered scope across concurrent snapshot waits', async () => {
  class SlotHost extends Host {
    slotTarget: HTMLSlotElement | null = null;
    override get assignedSlot(): HTMLSlotElement | null { return this.slotTarget; }
  }
  const outer = new Host();
  const shadowHost = new Host();
  shadowHost.parent = outer;
  const fakeShadow = new Host();
  Object.defineProperty(shadowHost, 'shadowRoot', { value: fakeShadow, configurable: true });
  const slotA = new Host();
  const slotB = new Host();
  const panelA = new Host();
  const panelB = new Host();
  panelA.parent = fakeShadow;
  panelB.parent = fakeShadow;
  slotA.parent = panelA;
  slotB.parent = panelB;

  const child = new SlotHost();
  child.parent = shadowHost;
  child.slotTarget = slotA as unknown as HTMLSlotElement;

  queueRenderWork(child, UPDATE_WORK);
  // Open two waits so the turn-scoped pending snapshot is materialized while child is in slotA.
  const unrelatedWait = whenRendered(outer, undefined, () => 'outer');
  const firstPanelWait = whenRendered(panelA, undefined, () => 'panelA-initial');

  // Reassign child from slotA -> slotB synchronously in the same turn without disconnecting.
  child.slotTarget = slotB as unknown as HTMLSlotElement;

  let panelBSettled = false;
  const panelBWait = whenRendered(panelB, undefined, () => {
    panelBSettled = true;
    return 'panelB-reassigned';
  });

  // panelA opened AFTER reassignment must NOT capture child; panelB MUST capture child.
  const panelAAfter = whenRendered(panelA, undefined, () => 'panelA-empty');
  assert.equal(await panelAAfter, 'panelA-empty');
  assert.equal(panelBSettled, false, 'new slot ancestor must capture pending reassigned child');

  finish(child);
  assert.equal(await panelBWait, 'panelB-reassigned');
  assert.equal(await unrelatedWait, 'outer');
  // Original panelA wait loses scope when child finishes under panelB.
  assert.equal(await firstPanelWait, undefined);
  assert.equal(observingRender, false);
});

test('snapshot lookup never invokes user-defined element getters on pending components', async () => {
  let getterCalls = 0;
  class HostWithElementGetter extends Host {
    get element(): never {
      getterCalls++;
      throw new Error('app element getter must not run');
    }
  }
  const container = new Host();
  const sibling = new Host();
  const child = new HostWithElementGetter();
  child.parent = container;

  queueRenderWork(child, UPDATE_WORK);
  // Open two waits so the second wait materializes and reads from the per-turn snapshot.
  const firstWait = whenRendered(sibling, undefined, () => 'sibling');
  const containerWait = whenRendered(container, undefined, () => 'container');

  finish(child);
  assert.deepEqual(await Promise.all([firstWait, containerWait]), ['sibling', 'container']);
  assert.equal(getterCalls, 0);
  assert.equal(observingRender, false);
});

test('same-turn reattachment of a detached gated child invalidates the opening snapshot', async () => {
  const parent = new Host();
  const otherA = new Host();
  const otherB = new Host();
  const gatedChild = new Host();

  // Child is stylesheet-gated, then temporarily detached.
  queueRenderWork(gatedChild, STYLE_WORK);
  gatedChild.connected = false;
  disconnectRenderWork(gatedChild);

  // Two concurrent waits build the shared per-turn snapshot while gatedChild is detached.
  const waitA = whenRendered(otherA, undefined, () => 'a');
  const waitB = whenRendered(otherB, undefined, () => 'b');

  // Re-append gatedChild under parent in the same turn (connectedCallback invokes renderWork.c).
  gatedChild.parent = parent;
  gatedChild.connected = true;
  disconnectRenderWork(gatedChild);

  let parentSettled = false;
  const parentWait = whenRendered(parent, undefined, () => {
    parentSettled = true;
    return 'parent-waited';
  });

  assert.deepEqual(await Promise.all([waitA, waitB]), ['a', 'b']);
  assert.equal(parentSettled, false, 'parent wait must capture reattached gated child');

  finish(gatedChild, STYLE_WORK);
  assert.equal(await parentWait, 'parent-waited');
  assert.equal(observingRender, false);
});

test('destroyRenderWork retires root waits before cancelling active tasks', async () => {
  const host = new Host();
  const task = startRenderTask(host);
  const plainWait = assertAbandoned(whenRendered(host));
  const cbWait = whenRendered(host, undefined, () => 'must-not-run');

  // Close initial enrollment first so the test fails if cancelRenderTask runs before cancelRoot.
  await Promise.resolve();

  // Simulate a lazyerror listener calling $destroy() while `host`'s task is active.
  const prev = enterRenderTask(task);
  try {
    destroyRenderWork(host);
  } finally {
    leaveRenderTask(prev);
  }

  assert.equal(await cbWait, undefined);
  await plainWait;
  assert.equal(observingRender, false);
});

test('a single pending slotted target does not degrade 400 non-slotted sibling waits to O(W*N)', async () => {
  class CountingHost extends Host {
    containsCalls = 0;
    override contains(other: Node | null): boolean {
      this.containsCalls++;
      return super.contains(other);
    }
  }
  class SlotTarget extends Host {
    slotTarget: HTMLSlotElement | null = null;
    override get assignedSlot(): HTMLSlotElement | null { return this.slotTarget; }
  }
  const container = new CountingHost();
  const slotted = new SlotTarget();
  const slot = new Host();
  slot.parent = container;
  slotted.parent = container;
  slotted.slotTarget = slot as unknown as HTMLSlotElement;
  queueRenderWork(slotted, UPDATE_WORK);

  const siblings: CountingHost[] = [];
  for (let i = 0; i < 400; i++) {
    const s = new CountingHost();
    s.parent = container;
    siblings.push(s);
    queueRenderWork(s, UPDATE_WORK);
  }

  const waits = siblings.map((s, i) => whenRendered(s, undefined, () => i));
  const totalContains = siblings.reduce((acc, s) => acc + s.containsCalls, 0);
  // With slotted work isolated in snapshot[1], 400 sibling waits check only the 1 slotted target,
  // not all 401 pending items (400 * 401 = 160,400).
  assert.ok(totalContains < 4_000, `expected O(W) contains calls, got ${totalContains}`);

  finish(slotted);
  for (const s of siblings) finish(s);
  const res = await Promise.all(waits);
  assert.equal(res[0], 0);
  assert.equal(res[399], 399);
  assert.equal(observingRender, false);
});

test('late shadow root attachment after snapshot build still captures newly slotted pending light work', async () => {
  class SlotHost extends Host {
    slotTarget: HTMLSlotElement | null = null;
    override get assignedSlot(): HTMLSlotElement | null { return this.slotTarget; }
  }
  const nativeParent = new Host();
  const lightChild = new SlotHost();
  lightChild.parent = nativeParent;
  const siblingA = new Host();
  const siblingB = new Host();

  queueRenderWork(lightChild, UPDATE_WORK);
  // Open two waits to materialize the turn-scoped snapshot before nativeParent gets a ShadowRoot.
  const waitA = whenRendered(siblingA, undefined, () => 'a');
  const waitB = whenRendered(siblingB, undefined, () => 'b');

  // Attach a late ShadowRoot to nativeParent and slot lightChild inside `section`.
  const fakeShadow = new Host();
  Object.defineProperty(fakeShadow, 'nodeType', { value: 11, configurable: true });
  Object.defineProperty(fakeShadow, 'host', { value: nativeParent, configurable: true });
  Object.defineProperty(nativeParent, 'shadowRoot', { value: fakeShadow, configurable: true });
  const section = new Host();
  section.parent = fakeShadow;
  section.getRootNode = () => fakeShadow;
  const slot = new Host();
  slot.parent = section;
  slot.getRootNode = () => fakeShadow;
  lightChild.slotTarget = slot as unknown as HTMLSlotElement;

  let sectionSettled = false;
  const sectionWait = whenRendered(section, undefined, () => {
    sectionSettled = true;
    return 'captured-late-shadow';
  });

  assert.deepEqual(await Promise.all([waitA, waitB]), ['a', 'b']);
  assert.equal(sectionSettled, false, 'section inside late ShadowRoot must wait for slotted lightChild');

  finish(lightChild);
  assert.equal(await sectionWait, 'captured-late-shadow');
  assert.equal(observingRender, false);
});

test('queuing new work inside a late ShadowRoot invalidates the snapshot so older slotted light work is captured', async () => {
  class SlotHost extends Host {
    slotTarget: HTMLSlotElement | null = null;
    override get assignedSlot(): HTMLSlotElement | null { return this.slotTarget; }
  }
  const nativeParent = new Host();
  const lightChild = new SlotHost();
  lightChild.parent = nativeParent;
  const siblingA = new Host();
  const siblingB = new Host();

  queueRenderWork(lightChild, UPDATE_WORK);
  const waitA = whenRendered(siblingA, undefined, () => 'a');
  const waitB = whenRendered(siblingB, undefined, () => 'b');

  // Attach late ShadowRoot and queue a new shadow child BEFORE opening the wait on `section`.
  const fakeShadow = new Host();
  Object.defineProperty(fakeShadow, 'nodeType', { value: 11, configurable: true });
  Object.defineProperty(fakeShadow, 'host', { value: nativeParent, configurable: true });
  Object.defineProperty(nativeParent, 'shadowRoot', { value: fakeShadow, configurable: true });
  const section = new Host();
  section.parent = fakeShadow;
  section.getRootNode = () => fakeShadow;
  const slot = new Host();
  slot.parent = section;
  slot.getRootNode = () => fakeShadow;
  lightChild.slotTarget = slot as unknown as HTMLSlotElement;

  const shadowChild = new Host();
  shadowChild.parent = fakeShadow;
  shadowChild.getRootNode = () => fakeShadow;
  queueRenderWork(shadowChild, UPDATE_WORK);

  let sectionSettled = false;
  const sectionWait = whenRendered(section, undefined, () => {
    sectionSettled = true;
    return 'captured-after-shadow-queue';
  });

  finish(shadowChild);
  assert.deepEqual(await Promise.all([waitA, waitB]), ['a', 'b']);
  assert.equal(sectionSettled, false, 'section must still wait for older slotted lightChild');

  finish(lightChild);
  assert.equal(await sectionWait, 'captured-after-shadow-queue');
  assert.equal(observingRender, false);

  // Host-queued variant: queuing work directly on nativeParent after late attachShadow()
  // must not mark the new ShadowRoot covered when nativeParent was already indexed in snapshot.
  const host2 = new Host();
  const light2 = new SlotHost();
  light2.parent = host2;
  queueRenderWork(light2, UPDATE_WORK);
  const w1 = whenRendered(siblingA, undefined, () => 'a2');
  const w2 = whenRendered(siblingB, undefined, () => 'b2');

  const shadow2 = new Host();
  Object.defineProperty(shadow2, 'nodeType', { value: 11, configurable: true });
  Object.defineProperty(shadow2, 'host', { value: host2, configurable: true });
  Object.defineProperty(host2, 'shadowRoot', { value: shadow2, configurable: true });
  const section2 = new Host();
  section2.parent = shadow2;
  section2.getRootNode = () => shadow2;
  const slot2 = new Host();
  slot2.parent = section2;
  slot2.getRootNode = () => shadow2;
  light2.slotTarget = slot2 as unknown as HTMLSlotElement;

  queueRenderWork(host2, UPDATE_WORK);
  let section2Settled = false;
  const section2Wait = whenRendered(section2, undefined, () => {
    section2Settled = true;
    return 'captured-after-host-queue';
  });

  finish(host2);
  assert.deepEqual(await Promise.all([w1, w2]), ['a2', 'b2']);
  assert.equal(section2Settled, false, 'section inside late ShadowRoot must still wait for light2 after host work');

  finish(light2);
  assert.equal(await section2Wait, 'captured-after-host-queue');
  assert.equal(observingRender, false);

  // Nested-shadow variant: queuing work inside a nested shadow root under a late-attached
  // outer ShadowRoot must invalidate the snapshot instead of marking the outer root covered.
  const outerHost = new Host();
  const outerLight = new SlotHost();
  outerLight.parent = outerHost;
  queueRenderWork(outerLight, UPDATE_WORK);
  const w3 = whenRendered(siblingA, undefined, () => 'a3');
  const w4 = whenRendered(siblingB, undefined, () => 'b3');

  const outerShadow = new Host();
  Object.defineProperty(outerShadow, 'nodeType', { value: 11, configurable: true });
  Object.defineProperty(outerShadow, 'host', { value: outerHost, configurable: true });
  Object.defineProperty(outerHost, 'shadowRoot', { value: outerShadow, configurable: true });
  const outerSection = new Host();
  outerSection.parent = outerShadow;
  outerSection.getRootNode = () => outerShadow;
  const outerSlot = new Host();
  outerSlot.parent = outerSection;
  outerSlot.getRootNode = () => outerShadow;
  outerLight.slotTarget = outerSlot as unknown as HTMLSlotElement;

  const innerHost = new Host();
  innerHost.parent = outerShadow;
  innerHost.getRootNode = () => outerShadow;
  const innerShadow = new Host();
  Object.defineProperty(innerShadow, 'nodeType', { value: 11, configurable: true });
  Object.defineProperty(innerShadow, 'host', { value: innerHost, configurable: true });
  Object.defineProperty(innerHost, 'shadowRoot', { value: innerShadow, configurable: true });
  const innerChild = new Host();
  innerChild.parent = innerShadow;
  innerChild.getRootNode = () => innerShadow;
  queueRenderWork(innerChild, UPDATE_WORK);

  let outerSectionSettled = false;
  const outerSectionWait = whenRendered(outerSection, undefined, () => {
    outerSectionSettled = true;
    return 'captured-after-nested-shadow-queue';
  });

  finish(innerChild);
  assert.deepEqual(await Promise.all([w3, w4]), ['a3', 'b3']);
  assert.equal(outerSectionSettled, false, 'outer section must still wait for slotted light work after nested shadow work');

  finish(outerLight);
  assert.equal(await outerSectionWait, 'captured-after-nested-shadow-queue');
  assert.equal(observingRender, false);

  // Closed-shadow variant: pending light child + pending closed-shadow child (host.shadowRoot === null)
  // invalidates snapshot during construction and falls back cleanly without throwing TypeError.
  const closedHost = new Host();
  const closedLight = new SlotHost();
  closedLight.parent = closedHost;
  const closedShadow = new Host();
  Object.defineProperty(closedShadow, 'nodeType', { value: 11, configurable: true });
  Object.defineProperty(closedShadow, 'host', { value: closedHost, configurable: true });
  const closedSection = new Host();
  closedSection.parent = closedShadow;
  closedSection.getRootNode = () => closedShadow;
  const closedSlot = new Host();
  closedSlot.parent = closedSection;
  closedSlot.getRootNode = () => closedShadow;
  const closedInner = new Host();
  closedInner.parent = closedShadow;
  closedInner.getRootNode = () => closedShadow;
  queueRenderWork(closedLight, UPDATE_WORK);
  queueRenderWork(closedInner, UPDATE_WORK);

  const unrelatedA = new Host();
  const unrelatedB = new Host();
  const uWaitA = whenRendered(unrelatedA, undefined, () => 'ua');
  const uWaitB = whenRendered(unrelatedB, undefined, () => 'ub');
  closedLight.slotTarget = closedSlot as unknown as HTMLSlotElement;
  let closedSectionSettled = false;
  const closedWait = whenRendered(closedSection, undefined, () => {
    closedSectionSettled = true;
    return 'closed-ok';
  });

  assert.deepEqual(await Promise.all([uWaitA, uWaitB]), ['ua', 'ub']);
  assert.equal(closedSectionSettled, false, 'section inside closed shadow root must wait for slotted light work');
  finish(closedInner);
  assert.equal(closedSectionSettled, false);
  finish(closedLight);
  assert.equal(await closedWait, 'closed-ok');
  assert.equal(observingRender, false);
});

test('no-op callback exits do not invalidate the shared turn snapshot across sibling waits', async () => {
  class CountingHost extends Host {
    containsCalls = 0;
    override contains(other: Node | null): boolean {
      this.containsCalls++;
      return super.contains(other);
    }
  }
  const container = new CountingHost();
  const siblings: CountingHost[] = [];
  for (let i = 0; i < 200; i++) {
    const s = new CountingHost();
    s.parent = container;
    siblings.push(s);
    queueRenderWork(s, UPDATE_WORK);
  }
  const waits: Array<Promise<number | undefined>> = [];
  for (let i = 0; i < siblings.length; i++) {
    const cbHost = new Host(); // has no pending render work of its own
    invokeRenderCallback(cbHost, () => {
      waits.push(whenRendered(siblings[i], undefined, () => i));
    });
  }
  const totalContains = siblings.reduce((acc, s) => acc + s.containsCalls, 0);
  // If no-op callback detach() cleared the snapshot, 200 waits would scan ~20,000+ pending items.
  assert.ok(totalContains < 1_000, `expected preserved snapshot, got ${totalContains} contains calls`);

  for (const s of siblings) finish(s);
  const res = await Promise.all(waits);
  assert.equal(res[0], 0);
  assert.equal(res[199], 199);
  assert.equal(observingRender, false);
});

test('pre-existing shadow roots receiving their first pending job do not rebuild the turn snapshot', async () => {
  let parentReads = 0;
  class ShadowTurn extends Host {
    override get parentNode(): ParentNode | null {
      parentReads++;
      return this.parent;
    }
  }
  const list = new Host();
  const turns: ShadowTurn[] = [];
  const shadowChildren: ShadowTurn[] = [];
  const waits: Array<Promise<number | undefined>> = [];

  for (let i = 0; i < 400; i++) {
    const turn = new ShadowTurn();
    turn.parent = list;
    const sr = new Host();
    Object.defineProperty(sr, 'nodeType', { value: 11, configurable: true });
    Object.defineProperty(sr, 'host', { value: turn, configurable: true });
    Object.defineProperty(turn, 'shadowRoot', { value: sr, configurable: true });
    const inner = new ShadowTurn();
    inner.parent = sr;
    inner.getRootNode = () => sr;
    turns.push(turn);
    shadowChildren.push(inner);

    // Queue host first, then shadow descendant, then open wait (common shadow-turn pattern).
    queueRenderWork(turn, UPDATE_WORK);
    queueRenderWork(inner, UPDATE_WORK);
    waits.push(whenRendered(turn, undefined, () => i));
  }

  // If queuing `inner` rebuilt the snapshot 399 times, parentReads would be > 150,000.
  assert.ok(parentReads < 20_000, `expected O(depth) parent reads without rebuilds, got ${parentReads}`);

  for (let i = 0; i < turns.length; i++) {
    finish(turns[i]);
    finish(shadowChildren[i]);
  }
  const res = await Promise.all(waits);
  assert.equal(res[0], 0);
  assert.equal(res[399], 399);
  assert.equal(observingRender, false);
});

test('synchronously flushed unobserved enqueueRender work is skipped in turn snapshot lookup', async () => {
  class RenderHost extends Host {
    rendered = 0;
    [RENDER](): void {
      this.rendered++;
      finishRender(this);
    }
  }
  const parent = new Host();
  const child = new RenderHost();
  child.parent = parent;
  const siblingA = new Host();
  const siblingB = new Host();

  enqueueRender(child);
  // Two unrelated waits build the snapshot while `child` has no observers.
  const waitA = whenRendered(siblingA, undefined, () => 'a');
  const waitB = whenRendered(siblingB, undefined, () => 'b');

  // Synchronously flush `child` before waiting on `parent` in the same turn.
  flushRender(child);
  assert.equal(child.rendered, 1);

  const parentWait = whenRendered(parent, undefined, () => 'parent-settled');
  assert.deepEqual(await Promise.all([waitA, waitB, parentWait]), ['a', 'b', 'parent-settled']);
  assert.equal(observingRender, false);
});

test('expectRenderRemoval handles range removal with null end and skips self-only waits', async () => {
  // 1. Bulk removal with `(anchor, null)` marks pending child as expected so parent settles.
  const parent = new Host();
  const child = new Host();
  child.parent = parent;
  const anchor = { nodeType: 8, nextSibling: child } as unknown as Node;
  Object.defineProperty(child, 'nextSibling', { value: null, configurable: true });

  queueRenderWork(parent, UPDATE_WORK);
  queueRenderWork(child, UPDATE_WORK);
  const parentWait = whenRendered(parent, undefined, () => 'settled-child-removed');
  await Promise.resolve();

  const prevExec = enterRenderWork(parent);
  const prev = expectRenderRemoval(anchor, null);
  child.connected = false;
  disconnectRenderWork(child);
  destroyRenderWork(child);
  finishRenderRemoval(prev);
  finishRenderWork(parent, UPDATE_WORK);
  leaveRenderWork(parent, prevExec);

  assert.equal(await parentWait, 'settled-child-removed');
  assert.equal(observingRender, false);

  // 2. Sibling enrolled mid-bulk-clear (when only parent was initially in `c.j`) must still be recognized as an expected removal.
  const sib1 = new Host();
  const sib2 = new Host();
  sib1.parent = parent;
  sib2.parent = parent;
  Object.defineProperty(sib1, 'nextSibling', { value: sib2, configurable: true });
  Object.defineProperty(sib2, 'nextSibling', { value: null, configurable: true });
  const bulkAnchor = { nodeType: 8, nextSibling: sib1 } as unknown as Node;

  queueRenderWork(parent, UPDATE_WORK);
  const midWait = whenRendered(parent, undefined, () => 'mid-clear-enrolled');
  await Promise.resolve();

  const prevExec2 = enterRenderWork(parent);
  const prev2 = expectRenderRemoval(bulkAnchor, null);
  sib1.connected = false;
  disconnectRenderWork(sib1);
  // sib1's disconnect synchronously enqueues render work on sib2 right before sib2 disconnects.
  queueRenderWork(sib2, UPDATE_WORK);
  sib2.connected = false;
  disconnectRenderWork(sib2);
  destroyRenderWork(sib2);
  finishRenderRemoval(prev2);
  finishRenderWork(parent, UPDATE_WORK);
  leaveRenderWork(parent, prevExec2);
  assert.equal(await midWait, 'mid-clear-enrolled');
  assert.equal(observingRender, false);
});

test('scheduler-driven target calling finishRender() then throwing rejects identically in solo and indexed modes', async () => {
  class ThrowingTarget extends Host {
    boom = new Error('render-after-finish-boom');
    [RENDER](): void {
      finishRender(this);
      throw this.boom;
    }
  }

  // 1. Solo mode (single plain waiter, no callback).
  const soloHost = new ThrowingTarget();
  enqueueRender(soloHost);
  const soloWait = whenRendered(soloHost);
  assert.throws(() => flushRender(soloHost), /render-after-finish-boom/);
  await assert.rejects(soloWait, /render-after-finish-boom/);
  assert.equal(observingRender, false);

  // 2. Indexed mode (two overlapping waiters / callback waiter).
  const indexedHost = new ThrowingTarget();
  enqueueRender(indexedHost);
  const indexedWait1 = whenRendered(indexedHost);
  const indexedWait2 = whenRendered(indexedHost, undefined, () => 'should-not-run');
  assert.throws(() => flushRender(indexedHost), /render-after-finish-boom/);
  await assert.rejects(indexedWait1, /render-after-finish-boom/);
  await assert.rejects(indexedWait2, /render-after-finish-boom/);
  assert.equal(observingRender, false);
});

test('solo mode promotes cleanly on descendant work, disconnect, and destroy', async () => {
  // 1. Promotion on descendant work: solo parent wait must stay open until child finishes.
  const parent = new Host();
  const child = new Host();
  child.parent = parent;
  queueRenderWork(parent, UPDATE_WORK);
  const parentWait = whenRendered(parent);
  queueRenderWork(child, UPDATE_WORK);
  finish(parent);

  let settled = false;
  void parentWait.then(() => { settled = true; });
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(settled, false, 'promoted solo wait must still wait for enrolled descendant');
  finish(child);
  await parentWait;
  assert.equal(observingRender, false);

  // 2. Promotion on root disconnect abandons solo wait and retires observer.
  const discHost = new Host();
  queueRenderWork(discHost, UPDATE_WORK);
  const discWait = assertAbandoned(whenRendered(discHost));
  discHost.connected = false;
  disconnectRenderWork(discHost);
  finish(discHost);
  await discWait;
  assert.equal(observingRender, false);

  // 3. Promotion on root destroy abandons solo wait and cleans up observer.
  const destHost = new Host();
  queueRenderWork(destHost, UPDATE_WORK);
  const destWait = assertAbandoned(whenRendered(destHost));
  destroyRenderWork(destHost);
  await destWait;
  assert.equal(observingRender, false);
});

test('plain solo wait survives sibling late-enrollment during scheduler-driven bulk removal', async () => {
  const sib1 = new Host();
  const sib2 = new Host();
  Object.defineProperty(sib1, 'nextSibling', { value: sib2, configurable: true });
  Object.defineProperty(sib2, 'nextSibling', { value: null, configurable: true });
  const bulkAnchor = { nodeType: 8, nextSibling: sib1 } as unknown as Node;

  class BulkRemovingHost extends Host {
    [RENDER](): void {
      const prev = expectRenderRemoval(bulkAnchor, null);
      try {
        sib1.connected = false;
        disconnectRenderWork(sib1);
        // sib1's disconnect callback synchronously queues render work on sib2
        // right before sib2 is torn down in the same bulk removal.
        queueRenderWork(sib2, UPDATE_WORK);
        sib2.connected = false;
        disconnectRenderWork(sib2);
        destroyRenderWork(sib2);
      } finally {
        finishRenderRemoval(prev);
        finishRender(this);
      }
    }
  }

  const parent = new BulkRemovingHost();
  sib1.parent = parent;
  sib2.parent = parent;

  enqueueRender(parent);
  // Plain waiter (no callback) enters `solo` mode before scheduler flushes `parent`.
  const plainWait = whenRendered(parent);
  flushRender(parent);
  await plainWait;
  assert.equal(observingRender, false);
});


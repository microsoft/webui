// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '@microsoft/webui-framework/lazy-hydration.js';
import { WebUIElement, attr, flush, observable } from '@microsoft/webui-framework';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { aotRegistry } from '@microsoft/webui-framework/aot-runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';

(window as unknown as { __cloneAotSpec?: (from: string, to: string) => void }).__cloneAotSpec = (from, to) => {
  const spec = aotRegistry.get(from);
  if (spec) aotRegistry.set(to, spec);
};
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { whenHydrated } from '@microsoft/webui-framework/hydration.js';
import {
  installInteractionHydration,
  wakeInteractionHydration,
} from '@microsoft/webui-framework/interaction-hydration.js';
import {
  resetStreamingModeForTests,
  STREAMING_BOUNDARY_ACTIVATE,
} from '../../../src/streaming-mode.js';

class CompletionRoot extends WebUIElement {
  @observable value = '0';
  @observable rows: Array<{ id: string; value: string }> = [];
  @observable complexRows: Array<{ id: string; value: string }> = [];
  @observable showUnloaded = false;
  @observable payload = { label: 'loaded' };
  @observable html = '';
  @observable showAction = false;
  declare actionButton: HTMLButtonElement;
  captureInChanged = false;
  throwInChanged = false;
  pending: Promise<void> | undefined;

  async revealAction(): Promise<void> {
    this.showAction = true;
    await this.$whenRendered();
    this.actionButton.focus();
  }

  valueChanged(): void {
    if (this.captureInChanged) this.pending = this.$whenRendered();
    if (this.throwInChanged) throw new Error('test callback failed');
  }
}

class CompletionChild extends WebUIElement {
  @attr value = '0';
  @observable derived = 1;
  @observable label = '';
  captureInChanged = false;
  pending: Promise<void> | undefined;

  valueChanged(_old: string | undefined, next: string): void {
    if (this.captureInChanged) this.pending = this.$whenRendered();
    this.derived = Number(next) + 1;
  }
}

class CompletionLeaf extends WebUIElement {
  @attr value = '0';
}

class CompletionLazy extends WebUIElement {
  @observable note = '';
}

class CompletionUnloaded extends WebUIElement {
  @observable payload = { label: '' };
}

class CompletionNotice extends WebUIElement {
  @observable items!: string[];
  @observable notice!: boolean;
  completion?: Promise<void>;

  async showNotice(): Promise<void> {
    this.notice = true;
    this.completion = this.$whenRendered();
    await this.completion;
  }
}

type CompletionOutcome =
  | { ok: true }
  | { ok: false; name: string; message: string };

function settleOutcome(promise: Promise<void>): Promise<CompletionOutcome> {
  return promise.then(
    () => ({ ok: true }),
    (error: unknown) => ({
      ok: false,
      name: error instanceof Error ? error.name : 'Error',
      message: error instanceof Error ? error.message : String(error),
    }),
  );
}

class CompletionEarlyChild extends WebUIElement {
  @observable label = '';
  hydratedCompletion?: Promise<CompletionOutcome>;
  changedCompletion?: Promise<CompletionOutcome>;

  labelChanged(): void {
    if (!this.changedCompletion) {
      this.changedCompletion = settleOutcome(this.$whenRendered());
    }
  }

  protected override hydratedCallback(): void {
    this.hydratedCompletion = settleOutcome(this.$whenRendered());
  }
}

class CompletionEarlyLazy extends WebUIElement {
  @observable note = '';
  hydratedCompletion?: Promise<CompletionOutcome>;

  protected override hydratedCallback(): void {
    this.hydratedCompletion = settleOutcome(this.$whenRendered());
  }
}

class CompletionEarlyParent extends WebUIElement {
  @observable earlyLabel = '';
  @observable note = '';
  declare earlyChild: CompletionEarlyChild;
  declare earlyLazy: CompletionEarlyLazy;
  hydratedCompletion?: Promise<CompletionOutcome>;
  hookCompletion?: Promise<CompletionOutcome>;

  protected override hydratedCallback(): void {
    const hook = window.__onEarlyParentHydrated;
    if (hook) {
      this.hookCompletion = settleOutcome(hook(this));
    }
    this.hydratedCompletion = settleOutcome(this.$whenRendered());
  }
}

class CompletionLateParent extends WebUIElement {
  @observable items: string[] = [];
}

declare global {
  interface Window {
    __defineCompletionUnloaded?: () => void;
    __defineCompletionLateParent?: () => void;
    __beforeEarlyParentDefine?: () => void;
    __onEarlyParentHydrated?: (parent: CompletionEarlyParent) => Promise<void>;
    __afterStartRuntime?: () => void;
    __hydrationFixture?: {
      flush: typeof flush;
      whenHydrated: typeof whenHydrated;
      installInteractionHydration: typeof installInteractionHydration;
      wakeInteractionHydration: typeof wakeInteractionHydration;
      resetStreamingModeForTests: typeof resetStreamingModeForTests;
      activateBoundary: typeof STREAMING_BOUNDARY_ACTIVATE;
    };
  }
}

window.__hydrationFixture = {
  flush,
  whenHydrated,
  installInteractionHydration,
  wakeInteractionHydration,
  resetStreamingModeForTests,
  activateBoundary: STREAMING_BOUNDARY_ACTIVATE,
};

((window.__webui ??= {}).templateHostExclusions ??= new Set())
  .add('test-completion-unloaded')
  .add('test-completion-late-parent');
window.__defineCompletionUnloaded = () => CompletionUnloaded.define('test-completion-unloaded');
window.__defineCompletionLateParent = () => CompletionLateParent.define('test-completion-late-parent');

CompletionRoot.define('test-completion-root');
CompletionChild.define('test-completion-child');
CompletionLeaf.define('test-completion-leaf');
CompletionLazy.define('test-completion-lazy');
CompletionNotice.define('test-completion-notice');
CompletionEarlyChild.define('test-completion-early-child');
CompletionEarlyLazy.define('test-completion-early-lazy');
startRuntime({ styles: linkStyles, staticHosts, renderCompletion });
window.__afterStartRuntime?.();
window.__beforeEarlyParentDefine?.();
CompletionEarlyParent.define('test-completion-early-parent');

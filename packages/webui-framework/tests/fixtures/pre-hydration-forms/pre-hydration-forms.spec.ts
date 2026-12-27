// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import type { TestLazyForm } from './element.js';

const fixture = '/pre-hydration-forms/fixture.html';

test.describe('build-time flagged pre-hydration form preservation', () => {
  test('compiler emits fc:1 only on form components and omits it on non-form components', async ({ page }) => {
    await page.goto(fixture);
    await expect(page.locator('test-static-card')).toHaveJSProperty('$ready', true);

    const flags = await page.evaluate(() => {
      const getFc = (window as unknown as { __aotFc?: (tag: string) => number | undefined }).__aotFc;
      return {
        staticCard: getFc?.('test-static-card'),
        interactionForm: getFc?.('test-interaction-form'),
        lazyForm: getFc?.('test-lazy-form'),
      };
    });
    expect(flags).toEqual({
      staticCard: undefined,
      interactionForm: 1,
      lazyForm: 1,
    });
  });

  test('preserves pre-hydration typing and exact mid-text caret/selection across w-hydrate="interaction"', async ({ page }) => {
    await page.goto(fixture);
    const query = page.locator('#ix-query');
    const note = page.locator('#ix-note');

    await expect(query).toHaveValue('Hello world');
    await expect(note).toHaveValue('Alpha Beta Gamma');

    // Focus input, place caret in the middle, and type while interaction hydration is gated.
    await query.focus();
    await query.evaluate((el: HTMLInputElement) => el.setSelectionRange(5, 5));
    await page.keyboard.type(' dear');
    await expect(query).toHaveValue('Hello dear world');

    // Release interaction hydration while caret is in the middle of the text.
    await page.evaluate(() => window.releaseFormInteraction());
    await expect(page.locator('test-interaction-form')).toHaveJSProperty('$ready', true);

    // Value, exact caret position, InputEvent payload, and reactive mirror (via replayed input) are all intact.
    await expect(query).toHaveValue('Hello dear world');
    await expect(page.locator('#ix-mirror')).toHaveText('Hello dear world');
    expect(await page.locator('test-interaction-form').evaluate(
      (el) => (el as unknown as { lastQueryInput: unknown }).lastQueryInput,
    )).toEqual({
      isInputEvent: true,
      data: 'r',
      inputType: 'insertText',
      isComposing: false,
    });
    expect(await query.evaluate((el: HTMLInputElement) => ({
      start: el.selectionStart,
      end: el.selectionEnd,
      focused: el.getRootNode() instanceof ShadowRoot
        ? (el.getRootNode() as ShadowRoot).activeElement === el
        : document.activeElement === el,
    }))).toEqual({ start: 10, end: 10, focused: true });

    // Subsequent reactive updates after hydration work normally.
    await page.locator('#ix-reset').click();
    await expect(query).toHaveValue('Reset query');
    await expect(note).toHaveValue('Reset note');
  });

  test('preserves directional textarea selection across w-hydrate="interaction"', async ({ page }) => {
    await page.goto(fixture);
    const note = page.locator('#ix-note');

    await note.focus();
    await note.evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(6, 10, 'backward'));
    await page.keyboard.type('DELTA');
    await note.evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(6, 11, 'backward'));

    await page.evaluate(() => window.releaseFormInteraction());
    await expect(page.locator('test-interaction-form')).toHaveJSProperty('$ready', true);

    await expect(note).toHaveValue('Alpha DELTA Gamma');
    await expect(page.locator('#ix-note-mirror')).toHaveText('Alpha DELTA Gamma');
    expect(await note.evaluate((el: HTMLTextAreaElement) => ({
      start: el.selectionStart,
      end: el.selectionEnd,
      direction: el.selectionDirection,
    }))).toEqual({ start: 6, end: 11, direction: 'backward' });
  });

  test('replays non-composed @change after edit and blur inside open Shadow DOM across w-hydrate="interaction"', async ({ page }) => {
    await page.goto(fixture);
    const commitInput = page.locator('#ix-commit');
    const commitMirror = page.locator('#ix-commit-mirror');

    await expect(commitInput).toHaveValue('initial commit');

    // Edit an @change-only text input inside open Shadow DOM, then blur BEFORE hydration releases.
    await commitInput.focus();
    await commitInput.fill('shadow blur commit');
    await page.locator('#outside-focus').focus();

    await page.evaluate(() => window.releaseFormInteraction());
    await expect(page.locator('test-interaction-form')).toHaveJSProperty('$ready', true);

    await expect(commitInput).toHaveValue('shadow blur commit');
    await expect(commitMirror).toHaveText('shadow blur commit');
  });

  test('preserves checkbox, radio (including external form= radios), select, text, and textarea edits against deferred writes during w-hydrate="lazy"', async ({ page }) => {
    await page.goto(fixture);
    const lazyHost = page.locator('#lazy-form');

    // Confirm lazy form is genuinely deferred offscreen.
    expect(await lazyHost.evaluate((el) => (el as unknown as { $hydrated: boolean }).$hydrated)).toBe(false);

    // Edit every control directly while deferred, and queue conflicting deferred writes
    // BEFORE hydration activates.
    const stillDeferred = await lazyHost.evaluate((el) => {
      const host = el as TestLazyForm;
      const root = host.shadowRoot!;
      const query = root.querySelector<HTMLInputElement>('#lz-query')!;
      const note = root.querySelector<HTMLTextAreaElement>('#lz-note')!;
      const agree = root.querySelector<HTMLInputElement>('#lz-agree')!;
      const radioPro = root.querySelector<HTMLInputElement>('input[type="radio"][name="lazy-plan"][value="pro"]')!;
      const extRadioPro = root.querySelector<HTMLInputElement>('#lz-ext-pro')!;
      const role = root.querySelector<HTMLSelectElement>('#lz-role')!;

      query.value = 'User typed draft';
      note.value = 'User multiline\nnote';
      agree.checked = true;
      radioPro.checked = true;
      extRadioPro.checked = true;
      role.value = 'editor';

      // Queue deferred writes with conflicting values (including 3rd radio 'team', external form 'team', & 3rd option 'admin'),
      // plus queued updates for untouched selects with a disabled first <optgroup> and a disabled <select>.
      host.setState({
        query: 'Stale SSR query',
        note: 'Stale SSR note',
        agree: false,
        plan: 'team',
        untouchedPlan: 'pro',
        extPlan: 'team',
        role: 'admin',
        sizeTwoRole: 'admin',
        groupedRole: 'admin',
        disabledRole: 'admin',
        status: 'deferred-status-applied',
      });
      return !(host as unknown as { $hydrated: boolean }).$hydrated;
    });
    expect(stillDeferred).toBe(true);

    // Scroll lazy form into view so lazy-hydration-coordinator wakes and hydrates it.
    await lazyHost.scrollIntoViewIfNeeded();
    await expect(lazyHost).toHaveJSProperty('$hydrated', true);

    // Every pre-hydration user edit survived deferred hydration & replayDeferredWrites,
    // while untouched selects (including disabled first <optgroup> and disabled <select>) and status applied the deferred write.
    const afterHydrate = await lazyHost.evaluate((el) => {
      const root = (el as TestLazyForm).shadowRoot!;
      const query = root.querySelector<HTMLInputElement>('#lz-query')!;
      const note = root.querySelector<HTMLTextAreaElement>('#lz-note')!;
      const agree = root.querySelector<HTMLInputElement>('#lz-agree')!;
      const radioPro = root.querySelector<HTMLInputElement>('input[type="radio"][name="lazy-plan"][value="pro"]')!;
      const radioTeam = root.querySelector<HTMLInputElement>('input[type="radio"][name="lazy-plan"][value="team"]')!;
      const untouchedFree = root.querySelector<HTMLInputElement>('#lz-untouched-free')!;
      const untouchedPro = root.querySelector<HTMLInputElement>('#lz-untouched-pro')!;
      const extRadioPro = root.querySelector<HTMLInputElement>('#lz-ext-pro')!;
      const extRadioTeam = root.querySelector<HTMLInputElement>('#lz-ext-team')!;
      const role = root.querySelector<HTMLSelectElement>('#lz-role')!;
      const sizeTwoRole = root.querySelector<HTMLSelectElement>('#lz-size2-role')!;
      const groupedRole = root.querySelector<HTMLSelectElement>('#lz-grouped-role')!;
      const disabledRole = root.querySelector<HTMLSelectElement>('#lz-disabled-role')!;
      const status = root.querySelector<HTMLOutputElement>('#lz-status')!;
      return {
        query: query.value,
        note: note.value,
        agree: agree.checked,
        radioPro: radioPro.checked,
        radioTeam: radioTeam.checked,
        untouchedFree: untouchedFree.checked,
        untouchedPro: untouchedPro.checked,
        extRadioPro: extRadioPro.checked,
        extRadioTeam: extRadioTeam.checked,
        role: role.value,
        sizeTwoRole: sizeTwoRole.value,
        groupedRole: groupedRole.value,
        disabledRole: disabledRole.value,
        status: status.textContent,
      };
    });
    expect(afterHydrate).toEqual({
      query: 'User typed draft',
      note: 'User multiline\nnote',
      agree: true,
      radioPro: true,
      radioTeam: false,
      untouchedFree: false,
      untouchedPro: true,
      extRadioPro: true,
      extRadioTeam: false,
      role: 'editor',
      sizeTwoRole: 'admin',
      groupedRole: 'admin',
      disabledRole: 'admin',
      status: 'deferred-status-applied',
    });

    // Subsequent reactive updates after hydration work normally on every control.
    await lazyHost.locator('#lz-agree').uncheck();
    await expect(lazyHost.locator('#lz-agree')).not.toBeChecked();
    await lazyHost.locator('#lz-apply').click();
    await expect(lazyHost.locator('#lz-status')).toHaveText('reactive-applied');
    await expect(lazyHost.locator('#lz-query')).toHaveValue('Updated query');
    await expect(lazyHost.locator('#lz-note')).toHaveValue('Updated note');
    await expect(lazyHost.locator('#lz-agree')).toBeChecked();
    await expect(lazyHost.locator('input[type="radio"][name="lazy-plan"][value="free"]')).toBeChecked();
    await expect(lazyHost.locator('#lz-ext-free')).toBeChecked();
    await expect(lazyHost.locator('#lz-role')).toHaveValue('viewer');
  });

  test('preserves focused mid-text selection and all edits when script upgrades visible lazy form', async ({ page }) => {
    const release = Promise.withResolvers<void>();
    await page.route('**/dist/pre-hydration-forms/element.js', async (route) => {
      await release.promise;
      await route.continue();
    });
    await page.goto(fixture, { waitUntil: 'commit' });

    const lazyHost = page.locator('#lazy-form');
    const query = lazyHost.locator('#lz-query');
    const agree = lazyHost.locator('#lz-agree');
    const radioPro = lazyHost.locator('input[type="radio"][name="lazy-plan"][value="pro"]');
    const role = lazyHost.locator('#lz-role');

    try {
      await lazyHost.scrollIntoViewIfNeeded();
      await query.fill('Typed before JS');
      await agree.check();
      await radioPro.check();
      await role.selectOption('editor');
      await query.focus();
      await query.evaluate((el: HTMLInputElement) => el.setSelectionRange(5, 11, 'forward'));
    } finally {
      release.resolve();
    }
    await page.waitForLoadState('load');
    await expect(lazyHost).toHaveJSProperty('$hydrated', true);

    await expect(query).toHaveValue('Typed before JS');
    await expect(agree).toBeChecked();
    await expect(radioPro).toBeChecked();
    await expect(role).toHaveValue('editor');
    expect(await query.evaluate((el: HTMLInputElement) => ({
      start: el.selectionStart,
      end: el.selectionEnd,
      direction: el.selectionDirection,
    }))).toEqual({ start: 5, end: 11, direction: 'forward' });
  });
});

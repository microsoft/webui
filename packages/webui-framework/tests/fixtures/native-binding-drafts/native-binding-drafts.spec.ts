// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';
import type { TestReconnectedDraft } from './element.js';

const fixture = '/native-binding-drafts/fixture.html';

test('preserves native edits through equivalent keyed and unkeyed repeats', async ({ page }) => {
  const release = Promise.withResolvers<void>();
  await page.route('**/dist/native-binding-drafts/element.js', async route => {
    await release.promise;
    await route.continue();
  });
  await page.goto(fixture, { waitUntil: 'commit' });

  const choice = page.getByRole('combobox', { name: 'Choice', exact: true });
  const keyedChoice = page.getByRole('combobox', { name: 'Keyed choice' });
  const checkbox = page.getByRole('checkbox', { name: 'Alpha enabled' });
  const draft = page.getByRole('textbox', { name: 'Alpha draft' });
  const revision = page.getByLabel('Revision');
  try {
    await expect(choice).toHaveValue('alpha');
    await expect(checkbox).not.toBeChecked();
    await expect(draft).toHaveValue('Initial');
    await choice.selectOption('beta');
    await keyedChoice.selectOption('beta');
    await checkbox.check();
    await draft.fill('Unsaved');
  } finally {
    release.resolve();
  }
  await page.waitForLoadState('load');

  for (const [button, step] of [
    ['Update unrelated state', '1'], ['Refresh choices', '2'], ['Relabel choices', '3'],
  ]) {
    await page.getByRole('button', { name: button }).click();
    await expect(revision).toHaveText(step);
    expect.soft(await choice.inputValue(), button).toBe('beta');
    expect.soft(await keyedChoice.inputValue(), button).toBe('beta');
    expect.soft(await checkbox.isChecked(), button).toBe(true);
    expect.soft(await draft.inputValue(), button).toBe('Unsaved');
  }
  await expect(choice.locator('option[value="beta"]')).toHaveText('New Beta label');
  await expect(keyedChoice.locator('option[value="beta"]')).toHaveText('New Beta label');
});

test('applies changed HTML defaults without overwriting live edits', async ({ page }) => {
  await page.goto(fixture);
  const choice = page.getByRole('combobox', { name: 'Choice', exact: true });
  const keyedChoice = page.getByRole('combobox', { name: 'Keyed choice' });
  const reusedCheckbox = page.getByRole('checkbox', { name: 'Alpha enabled' });
  const reusedDraft = page.getByRole('textbox', { name: 'Alpha draft' });
  const clearedDraft = page.getByRole('textbox', { name: 'Beta draft' });
  const mountedCheckbox = page.getByRole('checkbox', { name: 'Gamma enabled' });
  const mountedDraft = page.getByRole('textbox', { name: 'Gamma draft' });
  const revision = page.getByLabel('Revision');
  await choice.selectOption('beta');
  await keyedChoice.selectOption('beta');
  await reusedDraft.fill('Unsaved');
  await clearedDraft.fill('Clear this draft');

  await page.getByRole('button', { name: 'Change model' }).click();
  await expect(revision).toHaveText('1');
  await expect(choice).toHaveValue('gamma');
  await expect(keyedChoice).toHaveValue('gamma');
  await expect(reusedCheckbox).toBeChecked();
  await expect(reusedDraft).toHaveAttribute('value', 'Updated');
  await expect(reusedDraft).toHaveValue('Unsaved');
  await expect(clearedDraft).not.toHaveAttribute('value');
  await expect(clearedDraft).toHaveValue('Clear this draft');
  await expect(mountedCheckbox).toBeChecked();
  await expect(mountedCheckbox).toHaveValue('');
  await expect(mountedDraft).toHaveValue('New');

  await choice.selectOption('alpha');
  await reusedCheckbox.uncheck();
  await mountedCheckbox.uncheck();
  await reusedDraft.fill('New edit on existing input');
  await mountedDraft.fill('New edit on mounted input');
  await page.getByRole('button', { name: 'Refresh choices' }).click();
  await expect(revision).toHaveText('2');
  await expect(choice).toHaveValue('alpha');
  await expect(reusedCheckbox).not.toBeChecked();
  await expect(mountedCheckbox).not.toBeChecked();
  await expect(reusedDraft).toHaveValue('New edit on existing input');
  await expect(mountedDraft).toHaveValue('New edit on mounted input');
});

test('leaves live textarea, input, and plain boolean edits to the browser', async ({ page }) => {
  await page.goto(fixture);
  const note = page.getByRole('textbox', { name: 'Alpha note' });
  const normalized = page.getByRole('textbox', { name: 'Alpha normalized' });
  const checkbox = page.getByRole('checkbox', { name: 'Alpha plain' });
  const choice = page.getByRole('combobox', { name: 'Plain choice' });
  await note.fill('Textarea draft');
  await normalized.fill('Input draft');
  await checkbox.uncheck();
  await checkbox.check();
  await choice.selectOption('alpha');

  await page.getByRole('button', { name: 'Refresh choices' }).click();
  await expect(page.getByLabel('Revision')).toHaveText('1');
  expect.soft(await note.inputValue()).toBe('Textarea draft');
  expect.soft(await normalized.inputValue()).toBe('Input draft');
  expect.soft(await checkbox.isChecked()).toBe(true);
  expect.soft(await choice.inputValue()).toBe('alpha');

  await checkbox.uncheck();
  await choice.selectOption('beta');
  await page.getByRole('button', { name: 'Change model' }).click();
  await expect(page.getByLabel('Revision')).toHaveText('2');
  await expect(checkbox).toHaveJSProperty('defaultChecked', true);
  await expect(checkbox).not.toBeChecked();
  await expect(choice.locator('option[value="alpha"]')).toHaveJSProperty('defaultSelected', true);
  await expect(choice.locator('option[value="beta"]')).toHaveJSProperty('defaultSelected', false);
  await expect(choice).toHaveValue('beta');
});

test('applies a model change back to the SSR value after retained DOM reconnects', async ({ page }) => {
  await page.goto(fixture);
  const draft = page.getByRole('textbox', { name: 'Reconnect draft' });
  const host = page.locator('test-reconnected-draft');
  await host.evaluate((element: TestReconnectedDraft) => { element.note = 'Updated'; });
  await expect(draft).toHaveValue('Updated');

  const retained = await host.evaluate(async (element: TestReconnectedDraft) => {
    const parent = element.parentNode!;
    const input = element.shadowRoot!.querySelector('input');
    element.remove();
    await Promise.resolve();
    element.note = 'Initial note';
    parent.appendChild(element);
    return element.shadowRoot!.querySelector('input') === input;
  });
  expect(retained).toBe(true);
  await expect(draft).toHaveValue('Initial note');
});

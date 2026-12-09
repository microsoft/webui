// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { expect, test } from '@playwright/test';

interface BenchResult {
  iterations: number;
  bindings: { text: number; attr: number; boolAttr: number; total: number };
  singlePropMs: number;
  singlePropPerUpdate: number;
  allPropsMs: number;
  allPropsPerUpdate: number;
}

interface RepeatBenchResult {
  itemCount: number;
  updateIterations: number;
  createMs: number;
  create2Ms: number;
  updateMs: number;
  updatePerIterationMs: number;
  clearMs: number;
}

interface LargeRepeatBenchResult {
  baseCount: number;
  iterations: number;
  mountMs: number;
  insertPlusSiblingMs: number;
  perIterationMs: number;
}

test.describe('bench fixture', () => {
  test.beforeEach(async ({ page }) => {
    await page.goto('/bench/fixture.html');
    await page.waitForSelector('test-bench');
  });

  test('measures update performance baseline', async ({ page }) => {
    await page.locator('test-bench .run').click();

    await page.waitForFunction(
      () => (window as unknown as Record<string, unknown>).__benchResult != null,
    );

    const result = await page.evaluate(
      () => (window as unknown as Record<string, unknown>).__benchResult as BenchResult,
    );

    // Log results for comparison
    console.log('\n=== WebUI Framework Update Benchmark ===');
    console.log(`Bindings: ${result.bindings.total} (${result.bindings.text} text, ${result.bindings.attr} attr, ${result.bindings.boolAttr} bool)`);
    console.log(`Iterations: ${result.iterations}`);
    console.log(`Single prop mutation: ${result.singlePropMs}ms total, ${result.singlePropPerUpdate}ms/update`);
    console.log(`All props mutation:   ${result.allPropsMs}ms total, ${result.allPropsPerUpdate}ms/update`);
    console.log(`Ratio (single/all):   ${Math.round((result.singlePropPerUpdate / result.allPropsPerUpdate) * 100)}%`);
    console.log('=========================================\n');

    // Sanity checks — don't assert specific times (hardware-dependent),
    // just verify the benchmark ran and produced reasonable data.
    expect(result.iterations).toBe(10_000);
    expect(result.bindings.total).toBe(65);
    expect(result.singlePropMs).toBeGreaterThan(0);
    expect(result.allPropsMs).toBeGreaterThan(0);

    // The key metric for Phase 5: if per-path tracking works,
    // single-prop should be significantly faster than all-props.
    // Before Phase 5, they should be roughly similar (both walk all bindings).
    // After Phase 5, single-prop should be ~10x faster.
    //
    // We don't assert this ratio yet — this test captures the baseline.
  });

  test('measures repeat reconciliation performance', async ({ page }) => {
    await page.locator('test-bench-repeat .run-repeat').click();

    await page.waitForFunction(
      () =>
        (window as unknown as Record<string, unknown>).__repeatBenchResult !=
        null,
    );

    const result = await page.evaluate(
      () =>
        (window as unknown as Record<string, unknown>)
          .__repeatBenchResult as RepeatBenchResult,
    );

    console.log('\n=== WebUI Framework Repeat Benchmark ===');
    console.log(`Items: ${result.itemCount}`);
    console.log(`Iterations: ${result.updateIterations}`);
    console.log(`Create: ${result.createMs}ms`);
    console.log(`Cached create: ${result.create2Ms}ms`);
    console.log(
      `Update: ${result.updateMs}ms total, ${result.updatePerIterationMs}ms/iteration`,
    );
    console.log(`Clear: ${result.clearMs}ms`);
    console.log('=========================================\n');

    expect(result.itemCount).toBe(200);
    expect(result.updateIterations).toBe(200);
    expect(result.updateMs).toBeGreaterThan(0);
    expect(result.updatePerIterationMs).toBeGreaterThan(0);
  });

  test('measures 1,000-item repeat single-row insert + sibling prop update performance', async ({ page }) => {
    await page.locator('test-bench-large-repeat .run-large-repeat').click();

    await page.waitForFunction(
      () =>
        (window as unknown as Record<string, unknown>).__largeRepeatBenchResult !=
        null,
    );

    const result = await page.evaluate(
      () =>
        (window as unknown as Record<string, unknown>)
          .__largeRepeatBenchResult as LargeRepeatBenchResult,
    );

    console.log('\n=== WebUI Framework 1,000-Item Insert + Sibling Prop Benchmark ===');
    console.log(`Base items: ${result.baseCount} (7 bindings/row)`);
    console.log(`Iterations: ${result.iterations}`);
    console.log(`Mount 1,000 rows:          ${result.mountMs}ms`);
    console.log(`Insert 1 row + sibling:    ${result.insertPlusSiblingMs}ms total, ${result.perIterationMs}ms/iteration`);
    console.log('==================================================================\n');

    expect(result.baseCount).toBe(1_000);
    expect(result.iterations).toBe(50);
    expect(result.mountMs).toBeGreaterThan(0);
    expect(result.insertPlusSiblingMs).toBeGreaterThan(0);
    await expect(page.locator('test-bench-large-repeat .header')).toHaveText('tick-49');
    await expect(page.locator('test-bench-large-repeat .row')).toHaveCount(1_001);
    await expect(page.locator('test-bench-large-repeat .row').last()).toHaveAttribute('data-id', '1049');
  });
});

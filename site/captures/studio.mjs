// Screenshots of the real Studio interface (studio/ui), run against its mock backend:
//   (cd studio/ui && pnpm dev:mock)   # serves http://127.0.0.1:1421
//   node site/captures/studio.mjs <path to playwright-core>
// The mock replaces only the Tauri backend; the interface is the real one.
const { chromium } = await import(`${process.argv[2]}/index.mjs`);
import { fileURLToPath } from 'node:url';

const out = fileURLToPath(new URL('../src/assets/studio/', import.meta.url));
const browser = await chromium.launch();

for (const scheme of ['light', 'dark']) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, colorScheme: scheme, deviceScaleFactor: 1.5 });
  const p = await ctx.newPage();
  const open = async () => { await p.goto('http://127.0.0.1:1421/'); await p.waitForTimeout(2000); };
  const dialog = async (name) => {
    const b = await p.locator('dialog[open]').boundingBox();
    await p.screenshot({ path: `${out}${name}-${scheme}.png`, clip: { x: b.x + 2, y: b.y + 2, width: b.width - 4, height: b.height - 4 } });
  };

  // The canvas at a smaller window, so text stays readable when the picture is scaled to the page.
  await p.setViewportSize({ width: 1200, height: 720 });
  await open();
  await p.screenshot({ path: `${out}canvas-${scheme}.png` });
  await p.setViewportSize({ width: 1200, height: 720 });
  await open();
  await p.getByRole('button', { name: 'order', exact: true }).first().click();
  await p.waitForTimeout(500);
  await p.screenshot({ path: `${out}entity-${scheme}.png`, clip: { x: 1200 - 368, y: 45, width: 368, height: 675 } });
  // Dialogs at a narrower window: they keep their width, so the picture is not scaled down on the page.
  await p.setViewportSize({ width: 720, height: 860 });

  await open();
  await p.getByRole('button', { name: 'DDL' }).click(); await p.waitForTimeout(700);
  await dialog('ddl');

  // Snapshot, apply a fix, drop a table, preview the ALTER plan, review the approval.
  await open();
  await p.getByRole('button', { name: 'Snapshot' }).click();
  await p.getByPlaceholder('optional, e.g. v1').fill('before');
  await p.getByRole('button', { name: 'Create snapshot' }).click(); await p.waitForTimeout(800);
  await p.keyboard.press('Escape'); await p.waitForTimeout(300);
  await p.getByRole('button', { name: 'Apply fix PG002 on order', exact: true }).click(); await p.waitForTimeout(600);
  await p.getByRole('button', { name: 'audit_log' }).first().click(); await p.waitForTimeout(400);
  await p.keyboard.press('Delete'); await p.waitForTimeout(500);
  await p.getByRole('button', { name: 'Drop entity' }).last().click(); await p.waitForTimeout(800);
  await p.getByRole('button', { name: 'ALTER preview' }).click(); await p.waitForTimeout(400);
  await p.getByRole('button', { name: 'Generate preview' }).click(); await p.waitForTimeout(900);
  await dialog('alter');
  await p.getByRole('button', { name: 'Review and approve…' }).click(); await p.waitForTimeout(700);
  await dialog('approve');
  await ctx.close();
}
await browser.close();

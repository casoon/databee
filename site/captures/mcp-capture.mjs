// Talks JSON-RPC to `databee mcp serve` over stdio: the tools each profile adds, and one real
// changeset dry run (the model is not written).
//   node mcp-capture.mjs <databee binary> <project> > mcp.json
import { spawn } from 'node:child_process';
const [bin, project] = process.argv.slice(2);

async function session(profiles, run) {
  const child = spawn(bin, ['mcp', 'serve', '--transport', 'stdio', '--project', project, ...profiles.flatMap((p) => ['--profile', p])]);
  let buf = '';
  const waiting = new Map();
  child.stdout.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i); buf = buf.slice(i + 1);
      if (line.trim()) { const m = JSON.parse(line); waiting.get(m.id)?.(m); }
    }
  });
  let n = 0;
  const call = (method, params) => new Promise((res) => { const id = ++n; waiting.set(id, res); child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n'); });
  await call('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'capture', version: '0' } });
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
  const result = await run(call);
  child.kill();
  return result;
}

const names = (call) => call('tools/list', {}).then((r) => r.result.tools.map((t) => t.name).sort());
const reader = await session(['reader'], names);
const profiles = { reader };
for (const p of ['designer', 'generator', 'planner', 'operator', 'exporter']) {
  const all = await session([p], names);
  profiles[p] = all.filter((t) => !reader.includes(t));
}

// The reply, without the schema files the first write would create and without the fix patches.
const summarize = (r) => ({
  applied: r.applied,
  dry_run: r.dry_run,
  changed_files: r.changed_files.filter((f) => !f.path.startsWith('.databee/')),
  diagnostics: r.diagnostics.map((d) => ({ rule_id: d.rule_id, severity: d.severity, file: d.file, fix_available: Boolean(d.fix) })),
});
const exchange = await session(['designer'], async (call) => {
  const get = await call('tools/call', { name: 'schema_get', arguments: {} });
  const revision = get.result.structuredContent.revision;
  const args = {
    base_revision: revision,
    dry_run: true,
    ops: [{ op: 'add_field', entity: 'shop.orders', field: { name: 'shipped_at', type: { kind: 'timestamp', tz: true }, nullable: true } }],
  };
  const reply = await call('tools/call', { name: 'schema_apply_changeset', arguments: args });
  return { tool: 'schema_apply_changeset', arguments: { ...args, base_revision: revision.slice(0, 12) + '…' }, reply: summarize(reply.result.structuredContent) };
});
console.log(JSON.stringify({ profiles, exchange }, null, 2));

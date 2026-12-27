<script lang="ts">
  import { onMount } from 'svelte';
  import DiagList from './DiagList.svelte';
  import Modal from './Modal.svelte';
  import StaleCheck from './StaleCheck.svelte';
  import { getApi } from './api';
  import type { StudioStore } from './store.svelte';
  import type { DdlReport } from './types';

  let { store }: { store: StudioStore } = $props();
  let report = $state<DdlReport | null>(null);
  let failure = $state<string | null>(null);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  // For MongoDB the core writes a mongosh script, not SQL.
  const kind = $derived(store.readOnly ? 'Script' : 'DDL');

  onMount(async () => {
    try {
      report = await (await getApi()).generateDdl();
    } catch (e) {
      failure = String(e);
    }
  });

  async function regenerate() {
    try {
      report = await (await getApi()).generateDdl();
    } catch (e) {
      failure = String(e);
    }
  }

  async function copy() {
    if (!report) return;
    try {
      await navigator.clipboard.writeText(report.sql);
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => (copied = false), 2000);
    } catch (e) {
      failure = `Copy failed: ${e}`;
    }
  }
</script>

<Modal title={store.readOnly ? 'MongoDB script (mongosh)' : 'PostgreSQL DDL'} wide onclose={() => (store.dialog = null)}>
  {#if failure}<p class="error" role="alert">{failure}</p>{/if}
  {#if report}
    <StaleCheck {store} onreload={regenerate} />
    <DiagList diagnostics={report.diagnostics} compact />
    {#if report.sql}
      <p class="bar">
        <span class="muted">{report.statements} statements</span>
        <button type="button" onclick={copy}>{copied ? 'Copied' : 'Copy'}</button>
        <span class="sr-only" aria-live="polite">{copied ? `${kind} copied to clipboard` : ''}</span>
      </p>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre class="mono" tabindex="0" role="region" aria-label={kind}>{report.sql}</pre>
    {:else}
      <p class="muted">No script: fix the errors above first.</p>
    {/if}
  {:else if !failure}
    <p class="muted">Generating…</p>
  {/if}
</Modal>

<style>
  .bar {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  pre {
    max-height: 56vh;
    margin: 0;
    padding: 12px;
    overflow: auto;
    background: var(--databee-background);
    border: 1px solid var(--databee-line);
    border-radius: 6px;
    font-size: 12px;
    line-height: 1.5;
  }
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  .muted {
    color: var(--databee-muted);
  }
  .error {
    color: var(--databee-error);
  }
</style>

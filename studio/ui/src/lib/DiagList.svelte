<script lang="ts">
  import type { Diagnostic } from './types';

  let {
    diagnostics,
    onfix,
    compact = false,
    owner = '',
  }: { diagnostics: Diagnostic[]; onfix?: (d: Diagnostic) => void; compact?: boolean; owner?: string } = $props();
</script>

{#if diagnostics.length > 0}
  <ul class="diags" class:compact>
    {#each diagnostics as d, i (i)}
      <li class={d.severity}>
        <span class="rule mono">{d.rule_id}</span>
        <span class="msg">{d.message}</span>
        {#if onfix && d.fix}
          <button type="button" class="fix" aria-label="Apply fix {d.rule_id}{owner ? ' on ' + owner : ''}" onclick={() => onfix(d)}>Apply fix</button>
        {/if}
      </li>
    {/each}
  </ul>
{/if}

<style>
  .diags {
    margin: 4px 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 8px;
    padding: 4px 8px;
    margin-bottom: 4px;
    border-left: 3px solid var(--databee-muted);
    background: color-mix(in srgb, var(--databee-muted) 8%, transparent);
  }
  li.error {
    border-color: var(--databee-error);
    background: color-mix(in srgb, var(--databee-error) 12%, transparent);
  }
  li.warning {
    border-color: var(--databee-warning);
    background: color-mix(in srgb, var(--databee-warning) 12%, transparent);
  }
  .compact li {
    padding: 2px 6px;
    font-size: 12px;
  }
  .rule {
    font-size: 11px;
    color: var(--databee-muted);
  }
  .msg {
    flex: 1 1 12ch;
  }
  .fix {
    padding: 0 8px;
    font-size: 12px;
    color: var(--databee-accent);
    border-color: var(--databee-accent);
  }
</style>

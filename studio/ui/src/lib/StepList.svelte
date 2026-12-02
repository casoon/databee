<script lang="ts">
  import type { Step } from './types';

  let { steps }: { steps: Step[] } = $props();
</script>

<ol class="steps">
  {#each steps as s, i (i)}
    <li class:destructive={s.destructive}>
      <code class="sql">{s.sql};</code>
      <span class="tags">
        {#if s.destructive}<span class="tag-flag bad">destructive</span>{/if}
        {#if s.rewrite}<span class="tag-flag warn">rewrites table</span>{/if}
        {#if s.backfill_required}<span class="tag-flag warn">needs backfill</span>{/if}
        {#if s.lock !== 'none'}<span class="tag-flag">lock {s.lock.replaceAll('_', ' ')}</span>{/if}
        {#if !s.transactional}<span class="tag-flag">no transaction</span>{/if}
      </span>
      {#if s.note}<span class="note">{s.note}</span>{/if}
    </li>
  {/each}
</ol>

<style>
  .steps {
    margin: 0;
    padding: 0 0 0 24px;
  }
  li {
    padding: 4px 0;
    border-bottom: 1px solid var(--databee-line);
  }
  li.destructive {
    border-left: 3px solid var(--databee-error);
    margin-left: -8px;
    padding-left: 5px;
  }
  .sql {
    display: block;
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .note {
    display: block;
    color: var(--databee-muted);
    font-size: 12px;
  }
</style>

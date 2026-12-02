<script lang="ts">
  import type { Snippet } from 'svelte';

  let {
    title,
    onclose,
    wide = false,
    children,
  }: { title: string; onclose: () => void; wide?: boolean; children: Snippet } = $props();

  let el: HTMLDialogElement;
  const titleId = `dlg-${Math.random().toString(36).slice(2, 8)}`;

  $effect(() => {
    if (!el.open) {
      el.showModal();
      // Initial focus: [data-autofocus], else the first form field, else the first body button.
      const body = el.querySelector<HTMLElement>('.body');
      const target =
        body?.querySelector<HTMLElement>('[data-autofocus]') ??
        body?.querySelector<HTMLElement>('input:not([type=hidden]):not(:disabled), select:not(:disabled), textarea:not(:disabled)') ??
        body?.querySelector<HTMLElement>('button:not(:disabled)');
      (target ?? body)?.focus();
    }
  });
</script>

<dialog bind:this={el} {onclose} class:wide aria-labelledby={titleId}>
  <header>
    <h2 id={titleId}>{title}</h2>
    <button type="button" class="plain" aria-label="Close" onclick={() => el.close()}>×</button>
  </header>
  <div class="body" tabindex="-1">{@render children()}</div>
</dialog>

<style>
  dialog {
    width: min(520px, calc(100vw - 32px));
    max-height: calc(100vh - 48px);
    padding: 0;
    color: var(--databee-text);
    background: var(--databee-node);
    border: 1px solid var(--databee-line);
    border-radius: 8px;
    overflow: hidden;
  }
  dialog.wide {
    width: min(860px, calc(100vw - 32px));
  }
  dialog[open] {
    display: flex;
    flex-direction: column;
  }
  dialog::backdrop {
    background: rgb(0 0 0 / 0.45);
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 10px 16px;
    background: var(--databee-node-head);
    border-bottom: 1px solid var(--databee-line);
  }
  h2 {
    margin: 0;
    font-size: 14px;
  }
  .body {
    outline: none;
    padding: 16px;
    overflow-y: auto;
  }
</style>

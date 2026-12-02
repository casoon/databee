<script lang="ts">
  import { onMount } from 'svelte';
  import DiagList from './DiagList.svelte';
  import Modal from './Modal.svelte';
  import StaleCheck from './StaleCheck.svelte';
  import StepList from './StepList.svelte';
  import { getApi } from './api';
  import { canApprove, needsTypedName } from './edit';
  import type { StudioStore } from './store.svelte';
  import type { PlanShow } from './types';

  let { store, plan }: { store: StudioStore; plan: string } = $props();

  // The plan as the dialog shows it; its hash is what the approval sends back.
  let show = $state<PlanShow | null>(null);
  let typed = $state('');
  let result = $state<{ ok: boolean; message: string } | null>(null);

  onMount(async () => {
    try {
      show = await (await getApi()).planShow(plan);
    } catch (e) {
      result = { ok: false, message: String(e) };
    }
  });

  const destructive = $derived(show ? show.steps.filter((s) => s.destructive).length : 0);
  const rewrites = $derived(show ? show.steps.filter((s) => s.rewrite).length : 0);
  const backfills = $derived(show ? show.steps.filter((s) => s.backfill_required).length : 0);
  const locks = $derived(show ? show.steps.filter((s) => s.lock === 'access_exclusive').length : 0);

  async function refetch() {
    try {
      show = await (await getApi()).planShow(plan);
    } catch (e) {
      result = { ok: false, message: String(e) };
    }
  }

  async function approve() {
    if (!show) return;
    result = await store.approve(show, typed);
    if (result.ok) show = await (await getApi()).planShow(plan);
  }

  const back = () => (store.dialog = { kind: 'alter' });
</script>

<Modal title="Approve plan" wide onclose={back}>
  {#if show}
    <p>
      Plan <strong class="mono">{show.name}</strong> changes the database from <span class="mono">{show.from}</span>
      to <span class="mono">{show.to}</span> in {show.steps.length} steps. Approving records your consent; it does
      not run anything.
    </p>
    <h3>Risks</h3>
    <ul class="risks">
      <li class:bad={destructive > 0}>{destructive} destructive steps (data is lost)</li>
      <li class:warn={rewrites > 0}>{rewrites} steps rewrite a table</li>
      <li class:warn={backfills > 0}>{backfills} steps need a backfill</li>
      <li class:warn={locks > 0}>{locks} steps take an ACCESS EXCLUSIVE lock</li>
    </ul>
    <DiagList diagnostics={show.diagnostics} compact />
    <div class="steps"><StepList steps={show.steps} /></div>
    <p class="hash">Plan hash <code class="mono" aria-label="plan hash">{show.plan_hash}</code></p>
    {#if !show.intact}
      <p class="bad" role="alert">The plan file was changed after it was generated. Generate it again.</p>
    {/if}
    {#if show.approved}
      <p class="ok" role="status">This plan is approved.</p>
    {:else if needsTypedName(show)}
      <p class="bad">This plan has destructive steps. Type the plan name to confirm.</p>
      <label for="typed">Plan name <code>{show.name}</code></label>
      <input id="typed" bind:value={typed} autocomplete="off" spellcheck="false" />
    {/if}
    <StaleCheck {store} onreload={refetch} />
    <p class="actions">
      <button type="button" onclick={back}>Back</button>
      <button
        type="button"
        class={destructive > 0 ? 'danger-button' : 'primary'}
        disabled={!canApprove(show, typed, store.external !== null)}
        onclick={approve}
      >
        Approve plan
      </button>
    </p>
  {/if}
  {#if result}
    <p class={result.ok ? 'ok' : 'bad'} role={result.ok ? 'status' : 'alert'}>{result.message}</p>
  {/if}
</Modal>

<style>
  h3 {
    margin: 12px 0 4px;
    font-size: 11px;
    text-transform: uppercase;
    color: var(--databee-muted);
  }
  .risks {
    margin: 0;
    padding-left: 18px;
  }
  .steps {
    max-height: 30vh;
    overflow-y: auto;
    margin-top: 8px;
  }
  .hash {
    overflow-wrap: anywhere;
    color: var(--databee-muted);
    font-size: 12px;
  }
  .bad {
    color: var(--databee-error);
  }
  .warn {
    color: var(--databee-warning);
  }
  .ok {
    color: var(--databee-added);
  }
  .actions {
    display: flex;
    justify-content: space-between;
    margin-top: 12px;
  }
</style>

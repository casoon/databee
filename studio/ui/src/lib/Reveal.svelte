<script lang="ts">
  import { useSvelteFlow } from '@xyflow/svelte';
  import type { StudioStore } from './store.svelte';

  let { store }: { store: StudioStore } = $props();
  const flow = useSvelteFlow();

  // Fits the whole diagram (same options as the Fit View control) once the canvas has measured the nodes.
  $effect(() => {
    if (!store.fitPending) return;
    let tries = 0;
    let raf = 0;
    const go = () => {
      const ns = flow.getNodes();
      if (ns.length > 0 && ns.every((n) => n.measured?.width)) {
        void flow.fitView({ padding: '8%', maxZoom: 1 });
        store.fitPending = false;
      } else if (++tries < 60) raf = requestAnimationFrame(go);
      else store.fitPending = false;
    };
    raf = requestAnimationFrame(go);
    return () => cancelAnimationFrame(raf);
  });

  // Centers the view on a freshly created node once the canvas has measured it (keeps the zoom).
  $effect(() => {
    const id = store.revealId;
    if (!id) return;
    let tries = 0;
    let raf = 0;
    const go = () => {
      const n = flow.getNode(id);
      if (n?.measured?.width) {
        const zoom = flow.getViewport().zoom;
        void flow.fitView({ nodes: [{ id }], minZoom: zoom, maxZoom: zoom, duration: 200 });
        store.revealId = null;
      } else if (++tries < 30) raf = requestAnimationFrame(go);
      else store.revealId = null;
    };
    raf = requestAnimationFrame(go);
    return () => cancelAnimationFrame(raf);
  });
</script>

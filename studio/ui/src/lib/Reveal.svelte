<script lang="ts">
  import { tick } from 'svelte';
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
      } else if (++tries < 60) raf = setTimeout(go, 16);
      else store.fitPending = false;
    };
    raf = setTimeout(go, 16);
    return () => clearTimeout(raf);
  });

  // True if a node lies outside the visible canvas (e.g. under the side panel).
  const hasLost = () => {
    const canvas = document.querySelector('.canvas');
    if (!canvas) return false;
    const area = canvas.getBoundingClientRect();
    return [...canvas.querySelectorAll('.svelte-flow__node')].some((el) => {
      const b = el.getBoundingClientRect();
      return b.left < area.left || b.right > area.right || b.top < area.top || b.bottom > area.bottom;
    });
  };
  const dragging = () => document.querySelector('.canvas .svelte-flow__node.dragging') !== null;
  const refit = () => {
    void flow.fitView({ padding: '8%', maxZoom: 1 });
    outside = false;
  };
  // Whether nodes were outside the view the last time the user (not a model change) moved it.
  let outside = false;

  // The canvas size changed (window resized): refit if a node ended up outside the visible canvas, so nothing
  // sits beyond the side panel. A view the user set that still shows every node is kept.
  $effect(() => {
    let raf = 0;
    const schedule = () => {
      clearTimeout(raf);
      raf = setTimeout(() => {
        if (!dragging() && hasLost()) refit();
      });
    };
    let sampling = 0;
    const sample = () => {
      clearTimeout(sampling);
      sampling = setTimeout(() => (outside = hasLost()), 16);
    };
    // Only a pointer gesture that moved the viewport (a pan) counts as the user's choice; plain clicks do not.
    let start = flow.getViewport();
    const down = () => (start = flow.getViewport());
    const up = () => {
      const v = flow.getViewport();
      if (v.x !== start.x || v.y !== start.y || v.zoom !== start.zoom) sample();
    };
    const observer = new ResizeObserver(schedule);
    window.addEventListener('resize', schedule);
    // The parent is not in the document yet while this component mounts.
    let canvas: Element | null = null;
    const attach = setTimeout(() => {
      canvas = document.querySelector('.canvas');
      if (!canvas) return;
      observer.observe(canvas);
      canvas.addEventListener('pointerdown', down);
      canvas.addEventListener('pointerup', up);
      canvas.addEventListener('wheel', sample, { passive: true });
    });
    return () => (
      observer.disconnect(),
      window.removeEventListener('resize', schedule),
      canvas?.removeEventListener('pointerdown', down),
      canvas?.removeEventListener('pointerup', up),
      canvas?.removeEventListener('wheel', sample),
      clearTimeout(raf),
      clearTimeout(sampling),
      clearTimeout(attach)
    );
  });

  // The model changed (edit, reload) and the auto layout moved nodes: refit if that pushed a node out of view,
  // unless the user had panned or zoomed so that nodes were outside (on purpose) or a node is being dragged.
  $effect(() => {
    void store.schema?.revision;
    void store.auto;
    if (store.fitPending) return;
    let frames = 0;
    let raf = 0;
    let stopped = false;
    const go = () => {
      if (stopped || outside || store.fitPending || dragging()) return;
      if (hasLost()) refit();
      else if (++frames < 12) raf = setTimeout(go, 16);
    };
    // First check as soon as the nodes are rendered, so the view is settled before anyone interacts with it.
    void tick().then(go);
    return () => ((stopped = true), clearTimeout(raf));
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
      } else if (++tries < 30) raf = setTimeout(go, 16);
      else store.revealId = null;
    };
    raf = setTimeout(go, 16);
    return () => clearTimeout(raf);
  });
</script>

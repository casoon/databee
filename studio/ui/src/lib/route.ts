// The studio draws foreign keys with the router of the SVG renderer (databee-render's
// `route_edges`), compiled to WebAssembly by `pnpm wasm` (crates/databee-route-wasm).
import wasmUrl from './route/pkg/databee_route_wasm_bg.wasm?url';
import type { RouterInput } from './graph';

export interface Line {
  points: [number, number][];
  /** False if the router found no way around the boxes. */
  ok: boolean;
}

type Router = (input: string) => string;
let router: Router | null = null;
let loading: Promise<boolean> | null = null;

/** Loads the router once; resolves to false if it cannot be loaded (edges then keep the fallback path). */
export function loadRouter(): Promise<boolean> {
  loading ??= import('./route/pkg/databee_route_wasm.js')
    .then(async (m) => {
      await m.default({ module_or_path: wasmUrl });
      router = m.route;
      return true;
    })
    .catch((e) => {
      console.error('edge router not loaded', e);
      return false;
    });
  return loading;
}

/** Routes the edges of `input` by ID; empty until the router is loaded. */
export function routeEdges(input: RouterInput): Map<string, Line> {
  const out = new Map<string, Line>();
  if (!router || input.edges.length === 0) return out;
  const lines = JSON.parse(router(JSON.stringify({ boxes: input.boxes, edges: input.edges }))) as Line[];
  lines.forEach((l, i) => out.set(input.ids[i], l));
  return out;
}

/** SVG path through the points, with the corners rounded. */
export function linePath(points: [number, number][], radius = 6): string {
  if (points.length === 0) return '';
  let d = `M${points[0][0]},${points[0][1]}`;
  for (let i = 1; i < points.length - 1; i++) {
    const [px, py] = points[i - 1];
    const [x, y] = points[i];
    const [nx, ny] = points[i + 1];
    const r = Math.min(radius, Math.hypot(x - px, y - py) / 2, Math.hypot(nx - x, ny - y) / 2);
    const [ax, ay] = [x - Math.sign(x - px) * r, y - Math.sign(y - py) * r];
    const [bx, by] = [x + Math.sign(nx - x) * r, y + Math.sign(ny - y) * r];
    d += `L${ax},${ay}Q${x},${y} ${bx},${by}`;
  }
  const last = points[points.length - 1];
  return d + `L${last[0]},${last[1]}`;
}

/** +1 if a line end leaves its box to the right, -1 to the left (first segment of `points`). */
export function leavesRight(from: [number, number], next: [number, number]): number {
  return next[0] >= from[0] ? 1 : -1;
}

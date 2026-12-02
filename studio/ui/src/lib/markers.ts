// Crow's foot markers, drawn like databee-render's `marker` (draw.rs): `dx` is 1 if the line
// leaves the box to the right and -1 if it leaves to the left.

export type Card = '1' | '0..1' | '0..n' | '1..n';

export type Mark =
  | { kind: 'line'; x1: number; y1: number; x2: number; y2: number }
  | { kind: 'circle'; cx: number; cy: number; r: number };

export function crowMarker(px: number, py: number, dx: number, card: Card): Mark[] {
  const bar = (d: number): Mark => ({
    kind: 'line',
    x1: px + dx * d,
    y1: py - 5,
    x2: px + dx * d,
    y2: py + 5,
  });
  const circle = (d: number): Mark => ({ kind: 'circle', cx: px + dx * d, cy: py, r: 4 });
  const foot = (y: number): Mark => ({
    kind: 'line',
    x1: px + dx * 12,
    y1: py,
    x2: px,
    y2: py + y,
  });
  switch (card) {
    case '1':
      return [bar(8), bar(12)];
    case '0..1':
      return [bar(8), circle(16)];
    case '0..n':
      return [foot(-6), foot(0), foot(6), circle(20)];
    case '1..n':
      return [foot(-6), foot(0), foot(6), bar(16)];
  }
}

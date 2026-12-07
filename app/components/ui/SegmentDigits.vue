<script setup lang="ts">
// Seven-segment readout drawn in SVG: unlit segments show as a faint ghost
// "8", lit ones in the current text colour (violet LCD ink by default).
// Supports 0-9, ":", "-", "." and " ". No glow: flat ink only.
const { value, label, height = 22, ghost = true } = defineProps<{
  value: string;
  /** Screen-reader text; defaults to the value. */
  label?: string;
  /** Rendered height in px; width follows. */
  height?: number;
  ghost?: boolean;
}>();

type Segment = "a" | "b" | "c" | "d" | "e" | "f" | "g";

// 12×20 cell, segments as hexagons (from the design mockup).
const SEGMENTS: Record<Segment, string> = {
  a: "2,2 3,1 9,1 10,2 9,3 3,3",
  b: "10.5,2.5 11.5,3.5 11.5,8.5 10.5,9.5 9.5,8.5 9.5,3.5",
  c: "10.5,10.5 11.5,11.5 11.5,16.5 10.5,17.5 9.5,16.5 9.5,11.5",
  d: "2,18 3,17 9,17 10,18 9,19 3,19",
  e: "1.5,10.5 2.5,11.5 2.5,16.5 1.5,17.5 .5,16.5 .5,11.5",
  f: "1.5,2.5 2.5,3.5 2.5,8.5 1.5,9.5 .5,8.5 .5,3.5",
  g: "2,10 3,9 9,9 10,10 9,11 3,11",
};
const ALL = Object.keys(SEGMENTS) as Segment[];

const GLYPHS: Record<string, Segment[]> = {
  0: ["a", "b", "c", "d", "e", "f"],
  1: ["b", "c"],
  2: ["a", "b", "g", "e", "d"],
  3: ["a", "b", "g", "c", "d"],
  4: ["f", "g", "b", "c"],
  5: ["a", "f", "g", "c", "d"],
  6: ["a", "f", "g", "e", "c", "d"],
  7: ["a", "b", "c"],
  8: ALL,
  9: ["a", "b", "c", "d", "f", "g"],
  "-": ["g"],
  " ": [],
};

interface Cell {
  kind: "digit" | "colon" | "dot";
  x: number;
  lit: Segment[];
}

const SKEW_PAD = 2.8;

const layout = computed(() => {
  const cells: Cell[] = [];
  let x = 0;
  for (const ch of value) {
    if (ch === ":") {
      cells.push({ kind: "colon", x, lit: [] });
      x += 6;
    } else if (ch === ".") {
      cells.push({ kind: "dot", x, lit: [] });
      x += 4;
    } else {
      cells.push({ kind: "digit", x, lit: GLYPHS[ch] ?? [] });
      x += 14;
    }
  }
  // Trailing gap after the last digit cell isn't needed.
  const width = Math.max(1, x - (cells.at(-1)?.kind === "digit" ? 2 : 0)) + SKEW_PAD + 0.5;
  return { cells, width };
});
</script>

<template>
  <svg
    class="block shrink-0 overflow-visible"
    :viewBox="`0 0 ${layout.width} 20`"
    :height="height"
    :width="(height / 20) * layout.width"
    role="img"
    :aria-label="label ?? value"
  >
    <g :transform="`translate(${SKEW_PAD} 0) skewX(-8)`">
      <g v-for="(cell, i) in layout.cells" :key="i" :transform="`translate(${cell.x} 0)`">
        <template v-if="cell.kind === 'digit'">
          <template v-if="ghost">
            <polygon
              v-for="seg in ALL"
              :key="`g${seg}`"
              :points="SEGMENTS[seg]"
              fill="var(--nf-lcd-ghost)"
            />
          </template>
          <polygon v-for="seg in cell.lit" :key="seg" :points="SEGMENTS[seg]" fill="currentColor" />
        </template>
        <template v-else-if="cell.kind === 'colon'">
          <rect x=".5" y="5.5" width="2.2" height="2.2" fill="currentColor" />
          <rect x=".5" y="12.5" width="2.2" height="2.2" fill="currentColor" />
        </template>
        <rect v-else x=".5" y="16.8" width="2.2" height="2.2" fill="currentColor" />
      </g>
    </g>
  </svg>
</template>

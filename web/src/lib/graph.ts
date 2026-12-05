// A deterministic layout for the concept graph: one cluster per subject, then a short
// force relaxation so linked concepts pull together. No randomness: the map stays put.

import type { ConceptGraph } from '../types';

export interface Point {
  x: number;
  y: number;
}

export function layoutGraph(graph: ConceptGraph): { points: Map<string, Point>; width: number; height: number } {
  const groups = new Map<string, string[]>();
  for (const node of [...graph.nodes].sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id))) {
    const key = node.subjectId ?? '';
    groups.set(key, [...(groups.get(key) ?? []), node.id]);
  }

  const ids: string[] = [];
  const pos: Point[] = [];
  const home: Point[] = [];
  const clusters = [...groups.values()];
  const ring = clusters.length > 1 ? 130 + clusters.length * 45 : 0;
  clusters.forEach((members, g) => {
    const angle = (g / clusters.length) * Math.PI * 2 - Math.PI / 2;
    const centre = { x: Math.cos(angle) * ring * 1.5, y: Math.sin(angle) * ring };
    members.forEach((id, i) => {
      // Golden-angle spiral keeps neighbours apart from the start.
      const radius = 46 * Math.sqrt(i + 0.4);
      const turn = i * 2.39996;
      ids.push(id);
      home.push(centre);
      pos.push({ x: centre.x + Math.cos(turn) * radius, y: centre.y + Math.sin(turn) * radius });
    });
  });

  const index = new Map(ids.map((id, i) => [id, i]));
  const links = graph.edges.flatMap((edge) => {
    const a = index.get(edge.sourceId);
    const b = index.get(edge.targetId);
    return a === undefined || b === undefined ? [] : [[a, b] as const];
  });

  const steps = ids.length > 250 ? 40 : 140;
  for (let step = 0; step < steps; step++) {
    const cool = 1 - step / steps;
    const push = pos.map(() => ({ x: 0, y: 0 }));
    for (let i = 0; i < pos.length; i++) {
      for (let j = i + 1; j < pos.length; j++) {
        const dx = pos[i]!.x - pos[j]!.x;
        const dy = pos[i]!.y - pos[j]!.y;
        const distance = Math.hypot(dx, dy) || 1;
        if (distance > 220) continue;
        const force = 2400 / (distance * distance);
        push[i]!.x += (dx / distance) * force;
        push[i]!.y += (dy / distance) * force;
        push[j]!.x -= (dx / distance) * force;
        push[j]!.y -= (dy / distance) * force;
      }
    }
    for (const [a, b] of links) {
      const dx = pos[b]!.x - pos[a]!.x;
      const dy = pos[b]!.y - pos[a]!.y;
      const distance = Math.hypot(dx, dy) || 1;
      const force = (distance - 150) * 0.012;
      push[a]!.x += (dx / distance) * force;
      push[a]!.y += (dy / distance) * force;
      push[b]!.x -= (dx / distance) * force;
      push[b]!.y -= (dy / distance) * force;
    }
    pos.forEach((p, i) => {
      p.x += (push[i]!.x + (home[i]!.x - p.x) * 0.012) * cool;
      p.y += (push[i]!.y + (home[i]!.y - p.y) * 0.012) * cool;
    });
  }

  const margin = 90;
  const minX = Math.min(0, ...pos.map((p) => p.x)) - margin;
  const minY = Math.min(0, ...pos.map((p) => p.y)) - margin;
  const maxX = Math.max(0, ...pos.map((p) => p.x)) + margin;
  const maxY = Math.max(0, ...pos.map((p) => p.y)) + margin;
  return {
    points: new Map(ids.map((id, i) => [id, { x: pos[i]!.x - minX, y: pos[i]!.y - minY }])),
    width: maxX - minX,
    height: maxY - minY,
  };
}

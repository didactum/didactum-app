// Freehand stroke mechanics matching runtime/src/solve.ts (<didactum-scratchpad>).

export type Stroke = [number, number][];

export const INK_WIDTH = 480;
export const INK_HEIGHT = 280;
export const MAX_INK_DATA_URL_CHARS = 200_000;

export function pointerStrokePoint(
  canvas: HTMLCanvasElement,
  event: Pick<PointerEvent, 'clientX' | 'clientY'>,
): [number, number] {
  const box = canvas.getBoundingClientRect();
  const sx = box.width ? INK_WIDTH / box.width : 1;
  const sy = box.height ? INK_HEIGHT / box.height : 1;
  return [Math.round((event.clientX - box.left) * sx), Math.round((event.clientY - box.top) * sy)];
}

export function paintInkStrokes(
  ctx: CanvasRenderingContext2D | null | undefined,
  strokes: readonly Stroke[],
  strokeStyle: string,
): void {
  if (!ctx) return;
  ctx.clearRect(0, 0, INK_WIDTH, INK_HEIGHT);
  ctx.lineWidth = 2.5;
  ctx.lineCap = ctx.lineJoin = 'round';
  ctx.strokeStyle = strokeStyle || '#15251f';
  for (const stroke of strokes) {
    if (!stroke.length) continue;
    ctx.beginPath();
    stroke.forEach(([x, y], i) => (i ? ctx.lineTo(x, y) : ctx.moveTo(x, y)));
    if (stroke.length === 1) ctx.lineTo(stroke[0]![0] + 0.1, stroke[0]![1]);
    ctx.stroke();
  }
}

export function renderInkDataUrl(
  strokes: readonly Stroke[],
  canvas: HTMLCanvasElement | null,
  strokeStyle = '#15251f',
): string | undefined {
  if (!strokes.length) return undefined;
  let target = canvas;
  if (!target) {
    target = document.createElement('canvas');
    target.width = INK_WIDTH;
    target.height = INK_HEIGHT;
    paintInkStrokes(target.getContext?.('2d'), strokes, strokeStyle);
  }
  const image = target.toDataURL?.('image/png') ?? '';
  if (!image.startsWith('data:image/png;base64,')) return undefined;
  return image.length < MAX_INK_DATA_URL_CHARS ? image : undefined;
}

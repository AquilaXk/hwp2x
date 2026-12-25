import type { ColorRef, PageLayerTree, PaintOp, PathCmd } from './types.js';

export interface ReplayOptions {
  scale?: number;
  debugOverlay?: boolean;
}

function toCss(c: ColorRef): string {
  return `rgb(${c.r}, ${c.g}, ${c.b})`;
}

function applyPath(ctx: CanvasRenderingContext2D, cmds: PathCmd[]): void {
  ctx.beginPath();
  for (const cmd of cmds) {
    switch (cmd.c) {
      case 'moveTo':
        ctx.moveTo(cmd.x, cmd.y);
        break;
      case 'lineTo':
        ctx.lineTo(cmd.x, cmd.y);
        break;
      case 'quadTo':
        ctx.quadraticCurveTo(cmd.x1, cmd.y1, cmd.x, cmd.y);
        break;
      case 'curveTo':
        ctx.bezierCurveTo(cmd.x1, cmd.y1, cmd.x2, cmd.y2, cmd.x, cmd.y);
        break;
      case 'close':
        ctx.closePath();
        break;
    }
  }
}

function replayOp(ctx: CanvasRenderingContext2D, op: PaintOp): void {
  switch (op.op) {
    case 'fillRect': {
      ctx.fillStyle = toCss(op.color);
      ctx.fillRect(op.x, op.y, op.width, op.height);
      break;
    }
    case 'strokeLine': {
      ctx.save();
      ctx.strokeStyle = toCss(op.color);
      ctx.lineWidth = op.width;
      if (op.style === 'Dash' || op.style === 'LongDash') {
        ctx.setLineDash([5, 3]);
      } else if (op.style === 'Dot' || op.style === 'CircleDot') {
        ctx.setLineDash([1.5, 2.5]);
      } else if (op.style === 'DashDot') {
        ctx.setLineDash([6, 2, 1.5, 2]);
      } else {
        ctx.setLineDash([]);
      }
      ctx.beginPath();
      ctx.moveTo(op.x1, op.y1);
      ctx.lineTo(op.x2, op.y2);
      ctx.stroke();
      ctx.restore();
      break;
    }
    case 'drawEllipse': {
      ctx.save();
      ctx.beginPath();
      ctx.ellipse(op.cx, op.cy, op.rx, op.ry, 0, 0, Math.PI * 2);
      if (op.fill) {
        ctx.fillStyle = toCss(op.fill);
        ctx.fill();
      }
      if (op.stroke) {
        ctx.strokeStyle = toCss(op.stroke);
        ctx.lineWidth = op.stroke_width;
        ctx.stroke();
      }
      ctx.restore();
      break;
    }
    case 'fillPath': {
      ctx.save();
      applyPath(ctx, op.cmds);
      ctx.fillStyle = toCss(op.color);
      ctx.fill();
      ctx.restore();
      break;
    }
    case 'strokePath': {
      ctx.save();
      applyPath(ctx, op.cmds);
      ctx.strokeStyle = toCss(op.color);
      ctx.lineWidth = op.width;
      ctx.stroke();
      ctx.restore();
      break;
    }
    case 'drawImage': {
      if (typeof Image !== 'undefined') {
        const img = new Image();
        img.onload = () => {
          ctx.drawImage(img, op.x, op.y, op.width, op.height);
        };
        img.src = `data:${op.mime};base64,${op.data_base64}`;
      }
      break;
    }
    case 'textRun': {
      ctx.save();
      const style = `${op.italic ? 'italic ' : ''}${op.bold ? '700 ' : '400 '}${op.font_size_px.toFixed(2)}px ${op.font_family}`;
      ctx.font = style;
      ctx.fillStyle = toCss(op.color);
      ctx.fillText(op.text, op.x, op.y);
      if (op.underline) {
        ctx.strokeStyle = toCss(op.color);
        ctx.lineWidth = 0.9;
        ctx.beginPath();
        ctx.moveTo(op.x, op.y + 2);
        ctx.lineTo(op.x + op.width_px, op.y + 2);
        ctx.stroke();
      }
      if (op.strikeout) {
        ctx.strokeStyle = toCss(op.color);
        ctx.lineWidth = 0.9;
        ctx.beginPath();
        ctx.moveTo(op.x, op.y - op.font_size_px * 0.35);
        ctx.lineTo(op.x + op.width_px, op.y - op.font_size_px * 0.35);
        ctx.stroke();
      }
      ctx.restore();
      break;
    }
    case 'debugBox': {
      ctx.save();
      const color = op.is_table ? '#D93025' : '#1A73E8';
      ctx.strokeStyle = color;
      ctx.lineWidth = 0.8;
      ctx.setLineDash([3, 2]);
      ctx.strokeRect(op.x, op.y, op.width, op.height);
      ctx.setLineDash([]);
      ctx.font = '8px monospace';
      ctx.fillStyle = color;
      ctx.fillText(op.label, op.x + 2, Math.max(9, op.y + 9));
      ctx.restore();
      break;
    }
  }
}

/**
 * Replays a `PageLayerTree` (schemaVersion: 1) onto a Canvas2D context following the
 * canonical 4-plane contract: background -> behindText -> body -> inFrontOfText.
 */
export function replayPageLayerTree(
  canvas: HTMLCanvasElement,
  tree: PageLayerTree,
  options: ReplayOptions = {}
): void {
  const scale = options.scale ?? 1.0;
  const dpr = typeof window !== 'undefined' ? window.devicePixelRatio || 1 : 1;
  canvas.width = Math.ceil(tree.widthPx * scale * dpr);
  canvas.height = Math.ceil(tree.heightPx * scale * dpr);
  canvas.style.width = `${tree.widthPx * scale}px`;
  canvas.style.height = `${tree.heightPx * scale}px`;

  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  ctx.save();
  ctx.scale(scale * dpr, scale * dpr);

  for (const layer of tree.layers) {
    for (const op of layer.ops) {
      replayOp(ctx, op);
    }
  }

  if (options.debugOverlay && Array.isArray(tree.debugOps)) {
    for (const op of tree.debugOps) {
      replayOp(ctx, op);
    }
  }

  ctx.restore();
}

// 本体模式图的自环边程序：domain === range 的关系（依赖：人群→人群、
// 风险指向：人群→人群）。@sigma/edge-curve 的弧线程序算控制点要除以
// 两端距离，自环时距离为 0，整条边退化成看不见的点——面板里有、画布上没有。
//
// 这里把自环画成节点旁边的一个圆环：起点在节点边缘 φs 处、终点在 φe 处，
// 环心朝 u_loopAngle 方向偏出去，箭头落在终点、顺着切线指回节点——
// 「从人群出发、回到人群」。圆环用 48 段短线拼（直线程序画，没有除零），
// 箭头一个三角形。粗细走 minEdgeThickness 兜底，与其它边同一档。
//
// 多条自环共用一个节点时按 curvature（layOutParallelEdges 给的序号）把环
// 撑大一圈，不叠在一起。

import { EdgeProgram } from "sigma/rendering";
import type { ProgramInfo } from "sigma/rendering";
import type { EdgeDisplayData, NodeDisplayData, RenderParams } from "sigma/types";
import type { EdgeLabelDrawingFunction } from "sigma/rendering";
import { floatColor } from "sigma/utils";
import { CANVAS_FONT, CANVAS_LABEL_SIZE, CANVAS_TEXT_2 } from "./graphVisuals";

const { UNSIGNED_BYTE, FLOAT } = WebGLRenderingContext;

const UNIFORMS = [
  "u_matrix",
  "u_sizeRatio",
  "u_correctionRatio",
  "u_zoomRatio",
  "u_pixelRatio",
  "u_minEdgeThickness",
  "u_feather",
] as const;

/** 环的缺口正对节点：环心在节点右上（屏幕角 -45°），从环心看节点在
 *  135°，缺口 40° 以 135° 为中心——两端落在 115°/155°。屏幕上从 155°
 *  顺时针绕 320° 到 115°：从节点上方出来、绕一圈扎回节点右侧 */
const PHI_START = (155 * Math.PI) / 180;
const PHI_END = (115 * Math.PI) / 180;
const SWEEP = (320 * Math.PI) / 180;
const SEGMENTS = 48;
/** 环心方向（屏幕角）：节点右上方。多条自环不改方向，只撑半径 */
const LOOP_ANGLE = -Math.PI / 4;

const VERTICES_PER_EDGE = SEGMENTS * 6 + 3;

const VERTEX_SHADER_SOURCE = /*glsl*/ `
attribute vec4 a_id;
attribute vec4 a_color;
attribute vec2 a_position;
attribute vec2 a_center;
attribute vec2 a_normal;

uniform mat3 u_matrix;
uniform float u_sizeRatio;
uniform float u_correctionRatio;
uniform float u_zoomRatio;
uniform float u_pixelRatio;
uniform float u_minEdgeThickness;
uniform float u_feather;

varying vec4 v_color;
varying vec2 v_normal;
varying float v_thickness;
varying float v_feather;

const float bias = 255.0 / 254.0;

void main() {
  // a_position 是以「节点 size」为单位的偏移（processVisibleItem 里按
  // sourceData.size 展开），图坐标朝向（y 朝上）；a_center 是节点的归一化
  // 坐标。换算与 sigma 内置边程序的 webGLNodeRadius 同一公式：1 size 单位
  // = 2 × correctionRatio / sizeRatio 个图坐标单位，加在矩阵之前——相机
  // 缩放、画布尺寸全由矩阵和 sizeRatio 管
  float sizeUnitGL = 2.0 * u_correctionRatio / u_sizeRatio;
  vec2 center = a_center + a_position * sizeUnitGL;

  float normalLength = length(a_normal);
  vec2 unitNormal = normalLength > 0.0 ? a_normal / normalLength : vec2(0.0);
  float pixelsThickness = max(normalLength, u_minEdgeThickness * u_sizeRatio);
  float webGLThickness = pixelsThickness * u_correctionRatio / u_sizeRatio;

  gl_Position = vec4((u_matrix * vec3(center + unitNormal * webGLThickness, 1.0)).xy, 0.0, 1.0);

  v_thickness = webGLThickness / u_zoomRatio;
  v_normal = unitNormal;
  v_feather = u_feather * u_correctionRatio / u_zoomRatio / u_pixelRatio * 2.0;

  #ifdef PICKING_MODE
  v_color = a_id;
  #else
  v_color = a_color;
  #endif
  v_color.a *= bias;
}
`;

const FRAGMENT_SHADER_SOURCE = /*glsl*/ `
precision mediump float;

varying vec4 v_color;
varying vec2 v_normal;
varying float v_thickness;
varying float v_feather;

const vec4 transparent = vec4(0.0, 0.0, 0.0, 0.0);

void main(void) {
  #ifdef PICKING_MODE
  gl_FragColor = v_color;
  #else
  float dist = length(v_normal) * v_thickness;
  float t = smoothstep(v_thickness - v_feather, v_thickness, dist);
  gl_FragColor = mix(v_color, transparent, t);
  #endif
}
`;

/** 一条自环的几何，以节点半径为单位、屏幕朝向（y 朝下）。shader 把
 *  a_position 乘回像素（见 VERTEX_SHADER_SOURCE），标签这边自己乘 */
interface LoopGeometry {
  /** 环心相对节点的屏幕偏移 */
  ox: number;
  oy: number;
  r: number;
  /** 环上一点相对环心的屏幕偏移 */
  at: (phi: number) => [number, number];
  /** 屏幕上顺时针的切向（单位） */
  tangent: (phi: number) => [number, number];
}

function loopGeometry(nodeR: number, curvature: number): LoopGeometry {
  // 缺口半角 20°；两端点要落在节点边缘外：节点在环的缺口方向距离 d 处，
  // 端点到节点的距离 = sqrt(d² + r² − 2dr·cos20°)，取 d = 1.15·nodeR + r·cos20°
  // 时端点距节点 ≈ 1.15·nodeR，稳稳贴在壳外
  const gapHalf = (2 * Math.PI - SWEEP) / 2;
  const r = nodeR * 1.6 + (curvature - 1) * nodeR * 1.3;
  const d = nodeR * 1.15 + r * Math.cos(gapHalf);
  return {
    ox: Math.cos(LOOP_ANGLE) * d,
    oy: Math.sin(LOOP_ANGLE) * d,
    r,
    at: (phi) => [r * Math.cos(phi), r * Math.sin(phi)],
    tangent: (phi) => [-Math.sin(phi), Math.cos(phi)],
  };
}

export class EdgeSelfLoopProgram extends EdgeProgram<(typeof UNIFORMS)[number]> {
  drawLabel = drawSelfLoopLabel;

  getDefinition() {
    return {
      VERTICES: VERTICES_PER_EDGE,
      VERTEX_SHADER_SOURCE,
      FRAGMENT_SHADER_SOURCE,
      METHOD: WebGLRenderingContext.TRIANGLES,
      UNIFORMS,
      ATTRIBUTES: [
        { name: "a_position", size: 2, type: FLOAT },
        { name: "a_center", size: 2, type: FLOAT },
        { name: "a_normal", size: 2, type: FLOAT },
        { name: "a_color", size: 4, type: UNSIGNED_BYTE, normalized: true },
        { name: "a_id", size: 4, type: UNSIGNED_BYTE, normalized: true },
      ],
    };
  }

  processVisibleItem(
    edgeIndex: number,
    startIndex: number,
    sourceData: NodeDisplayData,
    _targetData: NodeDisplayData,
    data: EdgeDisplayData,
  ): void {
    const array = this.array;
    const thickness = data.size || 1;
    const color = floatColor(data.color);
    const curvature = (data as EdgeDisplayData & { curvature?: number }).curvature ?? 1;
    const nodeR = sourceData.size;
    // 几何以「节点半径像素」为单位（shader 里换算成 clip 长度，跟随节点
    // 缩放），缓冲里存图坐标朝向（y 朝上）
    const loop = loopGeometry(nodeR, curvature);
    const cx = sourceData.x, cy = sourceData.y;

    const put = (px: number, py: number, nx: number, ny: number) => {
      array[startIndex++] = px;
      array[startIndex++] = -py;
      array[startIndex++] = cx;
      array[startIndex++] = cy;
      array[startIndex++] = nx * thickness;
      array[startIndex++] = -ny * thickness;
      array[startIndex++] = color;
      array[startIndex++] = edgeIndex;
    };

    // 环：48 段短线，每段两个三角形；法向取切向转 90°（屏幕系）
    for (let i = 0; i < SEGMENTS; i++) {
      const p0 = PHI_START + (SWEEP * i) / SEGMENTS;
      const p1 = PHI_START + (SWEEP * (i + 1)) / SEGMENTS;
      const [a0x, a0y] = loop.at(p0);
      const [b0x, b0y] = loop.at(p1);
      const ax = loop.ox + a0x, ay = loop.oy + a0y;
      const bx = loop.ox + b0x, by = loop.oy + b0y;
      const [t0x, t0y] = loop.tangent(p0);
      const [t1x, t1y] = loop.tangent(p1);
      const n0x = -t0y, n0y = t0x, n1x = -t1y, n1y = t1x;
      put(ax, ay, n0x, n0y);
      put(ax, ay, -n0x, -n0y);
      put(bx, by, n1x, n1y);
      put(ax, ay, -n0x, -n0y);
      put(bx, by, n1x, n1y);
      put(bx, by, -n1x, -n1y);
    }

    // 箭头：终点处顺着切向的一个三角形，尖端扎向节点。尺寸也按节点半径
    const [e0x, e0y] = loop.at(PHI_END);
    const ex = loop.ox + e0x, ey = loop.oy + e0y;
    const [tx, ty] = loop.tangent(PHI_END);
    const headLen = Math.max(thickness * 3, nodeR * 0.6);
    const headHalf = Math.max(thickness * 1.5, nodeR * 0.3);
    const tipX = ex + tx * headLen, tipY = ey + ty * headLen;
    const baseX = ex - tx * headLen * 0.2, baseY = ey - ty * headLen * 0.2;
    put(tipX, tipY, 0, 0);
    put(baseX - ty * headHalf, baseY + tx * headHalf, 0, 0);
    put(baseX + ty * headHalf, baseY - tx * headHalf, 0, 0);
  }

  setUniforms(params: RenderParams, { gl, uniformLocations }: ProgramInfo): void {
    const { u_matrix, u_sizeRatio, u_correctionRatio, u_zoomRatio, u_pixelRatio, u_minEdgeThickness, u_feather } =
      uniformLocations;
    gl.uniformMatrix3fv(u_matrix, false, params.matrix);
    gl.uniform1f(u_sizeRatio, params.sizeRatio);
    gl.uniform1f(u_correctionRatio, params.correctionRatio);
    gl.uniform1f(u_zoomRatio, params.zoomRatio);
    gl.uniform1f(u_pixelRatio, params.pixelRatio);
    gl.uniform1f(u_minEdgeThickness, params.minEdgeThickness);
    gl.uniform1f(u_feather, params.antiAliasingFeather);
  }
}

/** 自环的标签：写在环心再往外一点，不压在节点名字上。与弧线程序的标签
 *  同一字号/颜色，只是位置换了 */
export const drawSelfLoopLabel: EdgeLabelDrawingFunction = (
  context,
  edgeData,
  sourceData,
) => {
  const label = edgeData.label;
  if (!label) return;
  const curvature = (edgeData as { curvature?: number }).curvature ?? 1;
  const node = sourceData as NodeDisplayData;
  const loop = loopGeometry(node.size, curvature);
  // canvas 是屏幕坐标：环心再往外一点，不压在节点名字上
  const lx = node.x + loop.ox + Math.cos(LOOP_ANGLE) * loop.r * 1.1;
  const ly = node.y + loop.oy + Math.sin(LOOP_ANGLE) * loop.r * 1.1;
  context.fillStyle = CANVAS_TEXT_2;
  context.font = `${CANVAS_LABEL_SIZE}px ${CANVAS_FONT}`;
  context.textAlign = "center";
  context.textBaseline = "middle";
  context.fillText(label, lx, ly);
};
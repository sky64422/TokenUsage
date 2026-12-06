import { describe, expect, it } from "vitest";
import { decodeLiquidFrame, liquidContrast, liquidWash } from "./liquid-frame";

const frame = (w: number, h: number, rgba: number[]) => {
  const buf = new ArrayBuffer(12 + rgba.length);
  const v = new DataView(buf);
  v.setUint32(0, 0x4c513031, false);
  v.setUint32(4, w, true);
  v.setUint32(8, h, true);
  new Uint8Array(buf, 12).set(rgba);
  return buf;
};
const gray = (v: number) => new Uint8ClampedArray([v, v, v, 255]);

describe("liquid frame decode, wash & contrast", () => {
  it("decodes valid LQ01 RGBA packets and rejects corrupt headers/lengths", () => {
    const px = decodeLiquidFrame(frame(2, 1, [10, 20, 30, 255, 40, 50, 60, 255]), 2, 1);
    expect([...px]).toEqual([10, 20, 30, 255, 40, 50, 60, 255]);
    expect(() => decodeLiquidFrame(new ArrayBuffer(8), 1, 1)).toThrow();
    expect(() => decodeLiquidFrame(frame(2, 1, [0, 0, 0, 255]), 2, 1)).toThrow();
    expect(() => decodeLiquidFrame(frame(1, 1, [0, 0, 0, 255]), 2, 1)).toThrow();
  });
  it("increases Glass wash on bright pixels while keeping dark scenes clear", () => {
    expect(liquidWash(gray(15))).toBeCloseTo(0.34, 2);
    expect(liquidWash(gray(245))).toBeCloseTo(0.72, 2);
  });
  it("switches Liquid foreground contrast with hysteresis and outlier rejection", () => {
    expect(liquidContrast(gray(220))).toBe("light");
    expect(liquidContrast(gray(35), "light")).toBe("dark");
    expect(liquidContrast(gray(158), "light")).toBe("light");
    expect(liquidContrast(gray(158), "dark")).toBe("dark");
    expect(liquidContrast(new Uint8ClampedArray([...gray(220), ...gray(20), ...gray(220)]))).toBe("light");
    expect(liquidContrast(new Uint8ClampedArray([...gray(20), ...gray(220), ...gray(20)]), "light")).toBe("dark");
  });
});

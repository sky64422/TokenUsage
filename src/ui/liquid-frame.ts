const HEADER_BYTES = 12;
const MAX_PADDED_PIXELS = 4_194_304;
const WASH_MIN = 0.34, WASH_MAX = 0.72;
const LUMA_BINS = 16, LUMA_SAMPLES = 256, LUMA_PERCENTILE = 0.95;
const CONTRAST_SAMPLES = 64, LIGHT_ENTER = 0.68, LIGHT_LEAVE = 0.56;

/** Validate dimensions before exposing the native RGBA buffer; no Blob or decoder. */
export function decodeLiquidFrame(data: ArrayBuffer, width: number, height: number): Uint8ClampedArray {
  if (data.byteLength < HEADER_BYTES) throw Error("Truncated Liquid frame");
  const v = new DataView(data);
  if (v.getUint32(0, false) !== 0x4c513031 || !Number.isInteger(width) || !Number.isInteger(height)
      || width <= 0 || height <= 0 || width * height > MAX_PADDED_PIXELS
      || v.getUint32(4, true) !== width || v.getUint32(8, true) !== height
      || data.byteLength !== HEADER_BYTES + width * height * 4) {
    throw Error("Invalid Liquid frame");
  }
  return new Uint8ClampedArray(data, HEADER_BYTES);
}

/** Dark scenes stay clear; bright areas receive enough smoke to keep white text readable. */
export function liquidWash(pixels: Uint8ClampedArray): number {
  const bins = new Uint16Array(LUMA_BINS);
  const stride = Math.max(1, Math.floor(pixels.length / 4 / LUMA_SAMPLES)) * 4;
  let count = 0;
  for (let i = 0; i < pixels.length; i += stride) {
    const light = pixels[i] * 0.2126 + pixels[i + 1] * 0.7152 + pixels[i + 2] * 0.0722;
    bins[Math.min(LUMA_BINS - 1, Math.floor(light / LUMA_BINS))]++;
    count++;
  }
  let cumulative = 0, bin = 0;
  for (; bin < LUMA_BINS - 1; bin++) {
    cumulative += bins[bin];
    if (cumulative >= count * LUMA_PERCENTILE) break;
  }
  return WASH_MIN + (WASH_MAX - WASH_MIN) * bin / (LUMA_BINS - 1);
}

/** Separate thresholds avoid flickering near the bright/dark boundary. */
export function liquidContrast(pixels: Uint8ClampedArray, previous = "dark"): string {
  if (!pixels.length) return previous;
  const threshold = previous === "light" ? LIGHT_LEAVE : LIGHT_ENTER;
  const stride = Math.max(1, Math.floor(pixels.length / 4 / CONTRAST_SAMPLES)) * 4;
  let total = 0, bright = 0;
  for (let i = 0; i < pixels.length; i += stride) {
    total++;
    if ((pixels[i] * 0.2126 + pixels[i + 1] * 0.7152 + pixels[i + 2] * 0.0722) / 255 >= threshold) bright++;
  }
  return !total ? previous : bright >= total - Math.floor(total / 2) ? "light" : "dark";
}

// Dependency-free ISO/IEC 18004 QR Code SVG generator (byte mode, EC level M, versions 1-14).
const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);
for (let i = 0, x = 1; i < 255; i++) {
  GF_EXP[i] = x;
  GF_LOG[x] = i;
  x <<= 1;
  if (x & 0x100) x ^= 0x11d;
}
for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255];

function gfMul(a, b) {
  return a && b ? GF_EXP[GF_LOG[a] + GF_LOG[b]] : 0;
}

function rsGenerator(degree) {
  let poly = [1];
  for (let i = 0; i < degree; i++) {
    const next = new Array(poly.length + 1).fill(0);
    const root = GF_EXP[i];
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], root);
    }
    poly = next;
  }
  return poly;
}

function rsRemainder(data, ecLen) {
  const gen = rsGenerator(ecLen);
  const buf = new Uint8Array(data.length + ecLen);
  buf.set(data);
  for (let i = 0; i < data.length; i++) {
    const factor = buf[i];
    if (factor !== 0) {
      for (let j = 0; j < gen.length; j++) buf[i + j] ^= gfMul(gen[j], factor);
    }
  }
  return buf.slice(data.length);
}

// EC Level M table: [version, totalCodewords, ecPerBlock, g1Blocks, g1Data, g2Blocks, g2Data, alignCoords]
const VERSIONS = [
  null,
  [1, 26, 10, 1, 16, 0, 0, []],
  [2, 44, 16, 1, 28, 0, 0, [6, 18]],
  [3, 70, 26, 1, 44, 0, 0, [6, 22]],
  [4, 100, 18, 2, 32, 0, 0, [6, 26]],
  [5, 134, 24, 2, 43, 0, 0, [6, 30]],
  [6, 172, 16, 4, 27, 0, 0, [6, 34]],
  [7, 196, 18, 4, 31, 0, 0, [6, 22, 38]],
  [8, 242, 22, 2, 38, 2, 39, [6, 24, 42]],
  [9, 292, 22, 3, 36, 2, 37, [6, 26, 46]],
  [10, 346, 26, 4, 43, 1, 44, [6, 28, 50]],
  [11, 404, 30, 1, 50, 4, 51, [6, 30, 54]],
  [12, 466, 22, 6, 36, 2, 37, [6, 32, 58]],
  [13, 532, 22, 8, 37, 1, 38, [6, 34, 62]],
  [14, 581, 24, 4, 40, 5, 41, [6, 26, 46, 66]],
];

function bchFormat(mask) {
  // EC Level M = 00
  const data = mask & 7;
  let rem = data << 10;
  for (let i = 4; i >= 0; i--) {
    if (rem & (1 << (i + 10))) rem ^= 0x537 << i;
  }
  return ((data << 10) | rem) ^ 0x5412;
}

function bchVersion(ver) {
  let rem = ver << 12;
  for (let i = 5; i >= 0; i--) {
    if (rem & (1 << (i + 12))) rem ^= 0x1f25 << i;
  }
  return (ver << 12) | rem;
}

export function qrMatrix(text) {
  const bytes = new TextEncoder().encode(text);
  let spec = null;
  for (let v = 1; v < VERSIONS.length; v++) {
    const s = VERSIONS[v];
    const dataCap = s[3] * s[4] + s[5] * s[6];
    const headerBits = 4 + (v < 10 ? 8 : 16);
    if (Math.ceil((headerBits + bytes.length * 8) / 8) <= dataCap) {
      spec = s;
      break;
    }
  }
  if (!spec) throw new Error('Text too long for QR code');

  const [ver, , ecPerBlock, g1Count, g1Data, g2Count, g2Data, align] = spec;
  const totalData = g1Count * g1Data + g2Count * g2Data;
  const bits = [];
  const push = (val, len) => {
    for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1);
  };
  push(0b0100, 4); // Byte mode
  push(bytes.length, ver < 10 ? 8 : 16);
  for (const b of bytes) push(b, 8);
  const maxBits = totalData * 8;
  for (let i = 0; i < 4 && bits.length < maxBits; i++) bits.push(0);
  while (bits.length % 8 !== 0) bits.push(0);
  const dataBytes = [];
  for (let i = 0; i < bits.length; i += 8) {
    let b = 0;
    for (let j = 0; j < 8; j++) b = (b << 1) | bits[i + j];
    dataBytes.push(b);
  }
  for (let pad = 0; dataBytes.length < totalData; pad++) {
    dataBytes.push(pad % 2 === 0 ? 0xec : 0x11);
  }

  const blocks = [];
  const ecBlocks = [];
  let offset = 0;
  for (const [count, size] of [[g1Count, g1Data], [g2Count, g2Data]]) {
    for (let i = 0; i < count; i++) {
      const slice = new Uint8Array(dataBytes.slice(offset, offset + size));
      offset += size;
      blocks.push(slice);
      ecBlocks.push(rsRemainder(slice, ecPerBlock));
    }
  }

  const codewords = [];
  const maxDataLen = Math.max(g1Data, g2Data);
  for (let i = 0; i < maxDataLen; i++) {
    for (const blk of blocks) if (i < blk.length) codewords.push(blk[i]);
  }
  for (let i = 0; i < ecPerBlock; i++) {
    for (const ec of ecBlocks) codewords.push(ec[i]);
  }

  const size = ver * 4 + 17;
  const mod = Array.from({ length: size }, () => new Uint8Array(size));
  const fixed = Array.from({ length: size }, () => new Uint8Array(size));
  const setFixed = (r, c, v) => {
    if (r >= 0 && r < size && c >= 0 && c < size) {
      mod[r][c] = v ? 1 : 0;
      fixed[r][c] = 1;
    }
  };

  const finder = (r0, c0) => {
    for (let dr = -1; dr <= 7; dr++) {
      for (let dc = -1; dc <= 7; dc++) {
        const inBox = dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6;
        const dark = inBox && (
          dr === 0 || dr === 6 || dc === 0 || dc === 6 ||
          (dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4)
        );
        setFixed(r0 + dr, c0 + dc, dark);
      }
    }
  };
  finder(0, 0);
  finder(0, size - 7);
  finder(size - 7, 0);

  for (let i = 8; i < size - 8; i++) {
    setFixed(6, i, i % 2 === 0);
    setFixed(i, 6, i % 2 === 0);
  }
  setFixed(size - 8, 8, 1);

  for (const r of align) {
    for (const c of align) {
      // Skip only the three finder-pattern corners (alignment centers on timing lines at 6 are required in v7+).
      if ((r <= 8 && c <= 8) || (r <= 8 && c >= size - 8) || (r >= size - 8 && c <= 8)) continue;
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          setFixed(r + dr, c + dc, Math.max(Math.abs(dr), Math.abs(dc)) !== 1);
        }
      }
    }
  }

  // Reserve format & version areas
  for (let i = 0; i < 9; i++) {
    if (!fixed[8][i]) setFixed(8, i, 0);
    if (!fixed[i][8]) setFixed(i, 8, 0);
  }
  for (let i = 0; i < 8; i++) {
    setFixed(8, size - 1 - i, 0);
    setFixed(size - 1 - i, 8, 0);
  }
  if (ver >= 7) {
    const vb = bchVersion(ver);
    for (let i = 0; i < 18; i++) {
      const bit = (vb >>> i) & 1;
      const r = Math.floor(i / 3);
      const c = size - 11 + (i % 3);
      setFixed(r, c, bit);
      setFixed(c, r, bit);
    }
  }

  // Place data bits in zigzag columns
  let bitIdx = 0;
  const totalBits = codewords.length * 8;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    const upward = ((right + 1) & 2) === 0;
    for (let step = 0; step < size; step++) {
      const r = upward ? size - 1 - step : step;
      for (let dx = 0; dx < 2; dx++) {
        const c = right - dx;
        if (fixed[r][c]) continue;
        let bit = 0;
        if (bitIdx < totalBits) {
          bit = (codewords[bitIdx >> 3] >>> (7 - (bitIdx & 7))) & 1;
          bitIdx++;
        }
        mod[r][c] = bit;
      }
    }
  }

  const maskFns = [
    (r, c) => (r + c) % 2 === 0,
    (r) => r % 2 === 0,
    (_, c) => c % 3 === 0,
    (r, c) => (r + c) % 3 === 0,
    (r, c) => (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0,
    (r, c) => ((r * c) % 2) + ((r * c) % 3) === 0,
    (r, c) => (((r * c) % 2) + ((r * c) % 3)) % 2 === 0,
    (r, c) => (((r + c) % 2) + ((r * c) % 3)) % 2 === 0,
  ];

  const applyMask = (m) => {
    const out = mod.map(row => new Uint8Array(row));
    const fn = maskFns[m];
    for (let r = 0; r < size; r++) {
      for (let c = 0; c < size; c++) {
        if (!fixed[r][c] && fn(r, c)) out[r][c] ^= 1;
      }
    }
    const fmt = bchFormat(m);
    for (let i = 0; i < 6; i++) out[8][i] = (fmt >>> (14 - i)) & 1;
    out[8][7] = (fmt >>> 8) & 1;
    out[8][8] = (fmt >>> 7) & 1;
    out[7][8] = (fmt >>> 6) & 1;
    for (let i = 0; i < 6; i++) out[5 - i][8] = (fmt >>> (5 - i)) & 1;
    for (let i = 0; i < 8; i++) out[8][size - 1 - i] = (fmt >>> i) & 1;
    for (let i = 0; i < 7; i++) out[size - 1 - i][8] = (fmt >>> (14 - i)) & 1;
    return out;
  };

  const penalty = (grid) => {
    let score = 0;
    for (let r = 0; r < size; r++) {
      let runH = 1, runV = 1;
      for (let c = 1; c < size; c++) {
        if (grid[r][c] === grid[r][c - 1]) runH++; else { if (runH >= 5) score += runH - 2; runH = 1; }
        if (grid[c][r] === grid[c - 1][r]) runV++; else { if (runV >= 5) score += runV - 2; runV = 1; }
      }
      if (runH >= 5) score += runH - 2;
      if (runV >= 5) score += runV - 2;
    }
    for (let r = 0; r < size - 1; r++) {
      for (let c = 0; c < size - 1; c++) {
        const s = grid[r][c] + grid[r][c + 1] + grid[r + 1][c] + grid[r + 1][c + 1];
        if (s === 0 || s === 4) score += 3;
      }
    }
    return score;
  };

  let best = null, bestScore = Infinity;
  for (let m = 0; m < 8; m++) {
    const candidate = applyMask(m);
    const s = penalty(candidate);
    if (s < bestScore) { bestScore = s; best = candidate; }
  }
  return best;
}

export function qrSvg(text, { margin = 3 } = {}) {
  const matrix = qrMatrix(text);
  const n = matrix.length;
  const full = n + margin * 2;
  let path = '';
  for (let r = 0; r < n; r++) {
    for (let c = 0; c < n; c++) {
      if (matrix[r][c]) path += `M${c + margin},${r + margin}h1v1h-1z`;
    }
  }
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${full} ${full}" shape-rendering="crispEdges" role="img" aria-label="Bitcoin address QR code"><rect width="${full}" height="${full}" fill="#ffffff"/><path d="${path}" fill="#14181d"/></svg>`;
}

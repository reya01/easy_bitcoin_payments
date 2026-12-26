/* Minimal QR Code generator (byte mode, error-correction level L, versions
 * 1-40, automatic mask choice). Original implementation for Easy Bitcoin
 * Payments, MIT-licensed with the rest of the repo, written to avoid a
 * third-party dependency (CSP is script-src 'self'; no build step).
 * Follows ISO/IEC 18004. Verified in CI-independent checks by decoding
 * generated codes with OpenCV for every version (see docs/REVIEW_*.md R3).
 * API: window.ebpQrSvg(text, {margin, dark, light}) -> SVG string.
 */
(function () {
  "use strict";
  // [ecCodewordsPerBlock, g1Blocks, g1DataCw, g2Blocks, g2DataCw] for level L.
  var L = [null,
    [7,1,19,0,0],[10,1,34,0,0],[15,1,55,0,0],[20,1,80,0,0],[26,1,108,0,0],
    [18,2,68,0,0],[20,2,78,0,0],[24,2,97,0,0],[30,2,116,0,0],[18,2,68,2,69],
    [20,4,81,0,0],[24,2,92,2,93],[26,4,107,0,0],[30,3,115,1,116],[22,5,87,1,88],
    [24,5,98,1,99],[28,1,107,5,108],[30,5,120,1,121],[28,3,113,4,114],[28,3,107,5,108],
    [28,4,116,4,117],[28,2,111,7,112],[30,4,121,5,122],[30,6,117,4,118],[26,8,106,4,107],
    [28,10,114,2,115],[30,8,122,4,123],[30,3,117,10,118],[30,7,116,7,117],[30,5,115,10,116],
    [30,13,115,3,116],[30,17,115,0,0],[30,17,115,1,116],[30,13,115,6,116],[30,12,121,7,122],
    [30,6,121,14,122],[30,17,122,4,123],[30,4,122,18,123],[30,20,117,4,118],[30,19,118,6,119]
  ];
  var EXP = new Uint8Array(512);
  var LOG = new Uint8Array(256);
  (function () {
    var x = 1;
    for (var i = 0; i < 255; i++) {
      EXP[i] = x;
      LOG[x] = i;
      x <<= 1;
      if (x & 256) x ^= 0x11d;
    }
    for (var j = 255; j < 512; j++) EXP[j] = EXP[j - 255];
  })();
  var RS_CACHE = {};
  function rsGen(n) {
    if (RS_CACHE[n]) return RS_CACHE[n];
    var g = new Uint8Array(n + 1);
    g[0] = 1;
    for (var i = 0; i < n; i++) {
      for (var j = i + 1; j >= 1; j--) {
        var prev = g[j - 1];
        if (prev) g[j] ^= EXP[LOG[prev] + i];
      }
    }
    RS_CACHE[n] = g;
    return g;
  }
  function rsRem(data, offset, len, n) {
    var g = rsGen(n), r = new Uint8Array(n);
    for (var i = 0; i < len; i++) {
      var f = data[offset + i] ^ r[0];
      if (f) {
        var lf = LOG[f];
        for (var j = 0; j < n - 1; j++) {
          var gj = g[j + 1];
          r[j] = r[j + 1] ^ (gj ? EXP[LOG[gj] + lf] : 0);
        }
        var gl = g[n];
        r[n - 1] = gl ? EXP[LOG[gl] + lf] : 0;
      } else {
        for (var k = 0; k < n - 1; k++) r[k] = r[k + 1];
        r[n - 1] = 0;
      }
    }
    return r;
  }
  function dataCap(v) { var t = L[v]; return t[1] * t[2] + t[3] * t[4]; }
  var ENC = new TextEncoder();

  function encodeData(bytes, v) {
    var cap = dataCap(v), out = new Uint8Array(cap), len = bytes.length;
    var p = 0, bitBuf = 0, bitLen = 0;
    function put(val, n) {
      bitBuf = (bitBuf << n) | val;
      bitLen += n;
      while (bitLen >= 8) {
        bitLen -= 8;
        out[p++] = (bitBuf >>> bitLen) & 0xff;
      }
    }
    put(4, 4);
    put(len, v < 10 ? 8 : 16);
    for (var i = 0; i < len; i++) put(bytes[i], 8);
    var remBits = cap * 8 - (p * 8 + bitLen);
    if (remBits > 0) put(0, remBits < 4 ? remBits : 4);
    if (bitLen > 0) out[p++] = (bitBuf << (8 - bitLen)) & 0xff;
    for (var pad = 0xec; p < cap; pad ^= 0xec ^ 0x11) out[p++] = pad;
    return out;
  }
  function interleave(data, v) {
    var t = L[v], ecLen = t[0], numBlocks = t[1] + t[3];
    var starts = new Int32Array(numBlocks), lens = new Int32Array(numBlocks), ecs = new Array(numBlocks);
    var pos = 0, i, b;
    for (i = 0; i < numBlocks; i++) {
      var n = i < t[1] ? t[2] : t[4];
      starts[i] = pos;
      lens[i] = n;
      ecs[i] = rsRem(data, pos, n, ecLen);
      pos += n;
    }
    var out = new Uint8Array(pos + ecLen * numBlocks), p = 0;
    var maxD = t[3] ? t[4] : t[2];
    for (i = 0; i < maxD; i++) {
      for (b = 0; b < numBlocks; b++) {
        if (i < lens[b]) out[p++] = data[starts[b] + i];
      }
    }
    for (i = 0; i < ecLen; i++) {
      for (b = 0; b < numBlocks; b++) out[p++] = ecs[b][i];
    }
    return out;
  }
  function alignPos(v) {
    if (v === 1) return [];
    var n = Math.floor(v / 7) + 2, size = v * 4 + 17;
    var step = v === 32 ? 26 : Math.ceil((v * 4 + 4) / (n * 2 - 2)) * 2;
    var r = [6];
    for (var p = size - 7; r.length < n; p -= step) r.splice(1, 0, p);
    return r;
  }
  function bch(val, poly, bitsLen, shift) {
    var r = val << shift;
    for (var i = bitsLen; i >= shift; i--) if ((r >>> i) & 1) r ^= poly << (i - shift);
    return r;
  }
  function build(v, codewords) {
    var size = v * 4 + 17, total = size * size;
    var m = new Uint8Array(total), fn = new Uint8Array(total), i;
    function set(x, y, dark) { var idx = y * size + x; m[idx] = dark ? 1 : 0; fn[idx] = 1; }
    function finder(cx, cy) {
      for (var dy = -4; dy <= 4; dy++) for (var dx = -4; dx <= 4; dx++) {
        var x = cx + dx, y = cy + dy; if (x < 0 || y < 0 || x >= size || y >= size) continue;
        var d = Math.max(Math.abs(dx), Math.abs(dy)); set(x, y, d !== 2 && d !== 4);
      }
    }
    finder(3, 3); finder(size - 4, 3); finder(3, size - 4);
    for (i = 8; i < size - 8; i++) { set(6, i, i % 2 === 0); set(i, 6, i % 2 === 0); }
    var ap = alignPos(v);
    for (var ai = 0; ai < ap.length; ai++) {
      var ay = ap[ai];
      for (var aj = 0; aj < ap.length; aj++) {
        var ax = ap[aj];
        if ((ax === 6 && ay === 6) || (ax === 6 && ay === size - 7) || (ax === size - 7 && ay === 6)) continue;
        for (var dy = -2; dy <= 2; dy++) for (var dx = -2; dx <= 2; dx++)
          set(ax + dx, ay + dy, Math.max(Math.abs(dx), Math.abs(dy)) !== 1);
      }
    }
    // Reserve format + version areas (drawn properly later).
    function drawFormat(mask, target, reserve) {
      var dst = target || m;
      var data = (1 << 3) | mask; // level L = 01
      var f = ((data << 10) | bch(data, 0x537, 14, 10)) ^ 0x5412;
      function put(x, y, val) {
        var idx = y * size + x;
        dst[idx] = val;
        if (reserve) fn[idx] = 1;
      }
      for (var k = 0; k <= 5; k++) put(8, k, (f >>> k) & 1);
      put(8, 7, (f >>> 6) & 1); put(8, 8, (f >>> 7) & 1); put(7, 8, (f >>> 8) & 1);
      for (k = 9; k < 15; k++) put(14 - k, 8, (f >>> k) & 1);
      for (k = 0; k < 8; k++) put(size - 1 - k, 8, (f >>> k) & 1);
      for (k = 8; k < 15; k++) put(8, size - 15 + k, (f >>> k) & 1);
      put(8, size - 8, 1);
    }
    drawFormat(0, m, true);
    if (v >= 7) {
      var vi = (v << 12) | bch(v, 0x1f25, 17, 12);
      for (i = 0; i < 18; i++) {
        var b = ((vi >>> i) & 1) !== 0, a = size - 11 + (i % 3), c = Math.floor(i / 3);
        set(a, c, b); set(c, a, b);
      }
    }
    // Place data bits in the zigzag.
    var totalBits = codewords.length * 8, idx = 0, up = true;
    for (var x = size - 1; x >= 1; x -= 2) {
      if (x === 6) x = 5;
      for (var n = 0; n < size; n++) {
        var y = up ? size - 1 - n : n, row = y * size;
        for (var s = 0; s < 2; s++) {
          var pos = row + (x - s);
          if (!fn[pos]) {
            m[pos] = idx < totalBits ? ((codewords[idx >> 3] >>> (7 - (idx & 7))) & 1) : 0;
            idx++;
          }
        }
      }
      up = !up;
    }
    return { m: m, fn: fn, size: size, drawFormat: drawFormat };
  }
  function applyMask(k, src, fn, dst, size) {
    var x, y, row, pos, inv;
    for (y = 0; y < size; y++) {
      row = y * size;
      for (x = 0; x < size; x++) {
        pos = row + x;
        if (fn[pos]) {
          dst[pos] = src[pos];
        } else {
          switch (k) {
            case 0: inv = ((x + y) & 1) === 0; break;
            case 1: inv = (y & 1) === 0; break;
            case 2: inv = x % 3 === 0; break;
            case 3: inv = (x + y) % 3 === 0; break;
            case 4: inv = (((x / 3) | 0) + (y >> 1)) % 2 === 0; break;
            case 5: inv = ((x * y) & 1) + ((x * y) % 3) === 0; break;
            case 6: inv = ((((x * y) & 1) + ((x * y) % 3)) & 1) === 0; break;
            default: inv = ((((x + y) & 1) + ((x * y) % 3)) & 1) === 0; break;
          }
          dst[pos] = inv ? (src[pos] ^ 1) : src[pos];
        }
      }
    }
  }
  function penalty(t, size) {
    var p = 0, x, y, row, run, prev, bits, v, dark = 0;
    // Rows: Rule 1 (runs >= 5), Rule 3 (11-bit finder-like pattern), Rule 2 (2x2), Rule 4 (dark count).
    for (y = 0; y < size; y++) {
      row = y * size;
      prev = t[row];
      dark += prev;
      run = 1;
      bits = prev;
      for (x = 1; x < size; x++) {
        v = t[row + x];
        dark += v;
        if (v === prev) {
          run++;
          if (run === 5) p += 3;
          else if (run > 5) p++;
        } else {
          prev = v;
          run = 1;
        }
        bits = ((bits << 1) | v) & 0x7ff;
        if (x >= 10 && (bits === 0x5d0 || bits === 0x05d)) p += 40;
      }
      if (y < size - 1) {
        var nextRow = row + size;
        for (x = 0; x < size - 1; x++) {
          var c = t[row + x];
          if (c === t[row + x + 1] && c === t[nextRow + x] && c === t[nextRow + x + 1]) p += 3;
        }
      }
    }
    // Columns: Rule 1 (runs >= 5) and Rule 3 (11-bit finder-like pattern).
    for (x = 0; x < size; x++) {
      prev = t[x];
      run = 1;
      bits = prev;
      var idx = x + size;
      for (y = 1; y < size; y++, idx += size) {
        v = t[idx];
        if (v === prev) {
          run++;
          if (run === 5) p += 3;
          else if (run > 5) p++;
        } else {
          prev = v;
          run = 1;
        }
        bits = ((bits << 1) | v) & 0x7ff;
        if (y >= 10 && (bits === 0x5d0 || bits === 0x05d)) p += 40;
      }
    }
    var total = size * size;
    p += Math.floor(Math.abs(dark * 20 - total * 10) / total) * 10;
    return p;
  }
  function encodeFlat(text, forceMask) {
    var bytes = ENC.encode(text), v = 1;
    while (v <= 40) {
      var need = 4 + (v < 10 ? 8 : 16) + bytes.length * 8;
      if (need <= dataCap(v) * 8) break;
      v++;
    }
    if (v > 40) throw new Error("text too long for a QR code");
    var qr = build(v, interleave(encodeData(bytes, v), v));
    var size = qr.size, total = size * size;
    var cur = new Uint8Array(total);
    if (forceMask != null) {
      applyMask(forceMask, qr.m, qr.fn, cur, size);
      qr.drawFormat(forceMask, cur, false);
      return { data: cur, size: size, version: v };
    }
    var best = new Uint8Array(total), bestP = Infinity;
    for (var k = 0; k < 8; k++) {
      applyMask(k, qr.m, qr.fn, cur, size);
      qr.drawFormat(k, cur, false);
      var pen = penalty(cur, size);
      if (pen < bestP) {
        bestP = pen;
        var tmp = best; best = cur; cur = tmp;
      }
    }
    return { data: best, size: size, version: v };
  }
  function encode(text, forceMask) {
    var q = encodeFlat(text, forceMask), size = q.size, data = q.data;
    var modules = new Array(size);
    for (var y = 0; y < size; y++) {
      var row = new Array(size), base = y * size;
      for (var x = 0; x < size; x++) row[x] = data[base + x] === 1;
      modules[y] = row;
    }
    return { modules: modules, size: size, version: q.version };
  }
  var HEX_COLOR = /^#[0-9a-f]{3,8}$/i;
  window.ebpQrSvg = function (text, opts) {
    opts = opts || {};
    var q = encodeFlat(text), data = q.data, sz = q.size;
    var rawMg = opts.margin == null ? 4 : Number(opts.margin);
    var mg = (isFinite(rawMg) && Math.floor(rawMg) === rawMg && rawMg >= 0 && rawMg <= 32) ? rawMg : 4;
    var light = (typeof opts.light === "string" && HEX_COLOR.test(opts.light)) ? opts.light : "#fff";
    var dark = (typeof opts.dark === "string" && HEX_COLOR.test(opts.dark)) ? opts.dark : "#000";
    var n = sz + mg * 2, d = [];
    for (var y = 0; y < sz; y++) {
      var row = y * sz, ym = y + mg, x = 0;
      while (x < sz) {
        if (!data[row + x]) { x++; continue; }
        var x0 = x;
        do { x++; } while (x < sz && data[row + x]);
        var run = x - x0;
        d.push("M" + (x0 + mg) + " " + ym + "h" + run + "v1h-" + run + "z");
      }
    }
    return '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ' + n + " " + n +
      '" shape-rendering="crispEdges" role="img" aria-label="QR code"><rect width="100%" height="100%" fill="' +
      light + '"/><path fill="' + dark + '" d="' + d.join("") + '"/></svg>';
  };
  window.ebpQrEncode = encode; // exposed for tests
})();

(() => {
  'use strict';
  // The remoteman band: one computer's desktop on four screens, with pen, controller,
  // camera, microphone and sound going back and forth. A 15 second loop, drawn from time alone.
  const cv = document.getElementById('streams');
  if (!cv) return;
  const ctx = cv.getContext('2d');
  const calm = matchMedia('(prefers-reduced-motion: reduce)').matches;
  const LOOP = 15;
  const BLUE = '#89b4fa', GREEN = '#a6e3a1', AMBER = '#f9e2af', TEXT = '#eef1f8', MUTED = '#8c92a4';
  const FEATS = [['sound', 11, 14], ['microphone', 8, 11], ['camera', 8, 11], ['pen', 2, 5], ['game controllers', 5, 8]];
  const DO = { tv: ['controller', 5, 8], ipad: ['pen', 2, 5], iphone: ['camera', 8, 11], android: ['microphone', 8, 11] };

  // Two layouts in design units: wide (1700×620) and narrow (600×1060).
  const WIDE = {
    W: 1700, H: 620, font: 16,
    src: { x: 60, y: 90, w: 560, h: 350 }, label: [60, 64], os: [340, 545],
    neck: [325, 452, 30, 53], base: [260, 505, 160, 10],
    dev: [
      { id: 'tv', name: 'Android TV', f: { x: 874, y: 54, w: 392, h: 226 }, r: 4, inset: [6, 6], legs: true, path: [[632, 265], [720, 265], [760, 330], [1070, 330], [1070, 300]] },
      { id: 'ipad', name: 'iPad', f: { x: 1340, y: 50, w: 300, h: 226 }, r: 18, inset: [14, 14], path: [[632, 265], [720, 265], [760, 330], [1490, 330], [1490, 278]] },
      { id: 'iphone', name: 'iPhone', f: { x: 900, y: 390, w: 320, h: 150 }, r: 30, inset: [30, 8], path: [[632, 265], [720, 265], [760, 330], [1060, 330], [1060, 388]] },
      { id: 'android', name: 'Android', f: { x: 1320, y: 390, w: 320, h: 150 }, r: 22, inset: [12, 10], path: [[632, 265], [720, 265], [760, 330], [1480, 330], [1480, 388]] },
    ],
    feats: { x: 60, y: 592, wrap: 9e9 }, lock: [1640, 592, 'right'],
  };
  const NARROW = {
    W: 600, H: 1060, font: 19,
    src: { x: 52, y: 74, w: 496, h: 310 }, label: [40, 44], os: [300, 462],
    neck: [285, 396, 30, 36], base: [230, 432, 140, 10],
    dev: [
      { id: 'tv', name: 'Android TV', f: { x: 30, y: 512, w: 250, h: 150 }, r: 4, inset: [5, 5], legs: true, path: [[300, 486], [300, 587], [282, 587]] },
      { id: 'ipad', name: 'iPad', f: { x: 320, y: 500, w: 250, h: 188 }, r: 16, inset: [12, 12], path: [[300, 486], [300, 594], [318, 594]] },
      { id: 'iphone', name: 'iPhone', f: { x: 30, y: 740, w: 250, h: 118 }, r: 24, inset: [24, 7], path: [[300, 486], [300, 799], [282, 799]] },
      { id: 'android', name: 'Android', f: { x: 320, y: 740, w: 250, h: 118 }, r: 18, inset: [10, 8], path: [[300, 486], [300, 799], [318, 799]] },
    ],
    feats: { x: 40, y: 920, wrap: 560 }, lock: [300, 1010, 'center'],
  };

  const clamp = (x) => (x < 0 ? 0 : x > 1 ? 1 : x);
  const ease = (x) => 1 - Math.pow(1 - clamp(x), 3);
  const frac = (x) => x - Math.floor(x);
  const on = (t, a, b) => clamp((t - a) / 0.3) * clamp((b - t) / 0.3);
  function rrect(x, y, w, h, r) {
    ctx.beginPath(); ctx.moveTo(x + r, y); ctx.arcTo(x + w, y, x + w, y + h, r); ctx.arcTo(x + w, y + h, x, y + h, r);
    ctx.arcTo(x, y + h, x, y, r); ctx.arcTo(x, y, x + w, y, r); ctx.closePath();
  }
  function along(pts, q) {
    let total = 0; const seg = [];
    for (let i = 1; i < pts.length; i++) { const l = Math.hypot(pts[i][0] - pts[i - 1][0], pts[i][1] - pts[i - 1][1]); seg.push(l); total += l; }
    let d = clamp(q) * total;
    for (let i = 0; i < seg.length; i++) {
      if (d <= seg[i] || i === seg.length - 1) { const k = seg[i] ? d / seg[i] : 0; return [pts[i][0] + (pts[i + 1][0] - pts[i][0]) * k, pts[i][1] + (pts[i + 1][1] - pts[i][1]) * k]; }
      d -= seg[i];
    }
    return pts[pts.length - 1];
  }

  // The handwriting the pen leaves, in the paint window's own 0..1 space.
  const INK = [];
  for (let i = 0; i <= 120; i++) { const s = i / 120, a = Math.PI * 2 * 4.5 * s; INK.push([0.12 + 0.74 * s + 0.05 * Math.sin(a), 0.55 - 0.2 * Math.cos(a) * (0.7 + 0.3 * Math.sin(s * 3))]); }
  const STARS = Array.from({ length: 16 }, (_, i) => [frac(i * 0.618), 0.12 + 0.8 * frac(i * 0.377), 0.5 + frac(i * 0.271)]);

  // The computer's desktop, drawn the same on every screen it reaches.
  function desktop(r, t, alpha) {
    const X = (u) => r.x + u * r.w, Y = (v) => r.y + v * r.h, s = r.w / 560;
    ctx.save(); ctx.globalAlpha = alpha;
    ctx.beginPath(); ctx.rect(r.x, r.y, r.w, r.h); ctx.clip();
    const g = ctx.createLinearGradient(r.x, r.y, r.x + r.w, r.y + r.h);
    g.addColorStop(0, '#1b2546'); g.addColorStop(1, '#0c0f1e');
    ctx.fillStyle = g; ctx.fillRect(r.x, r.y, r.w, r.h);
    ctx.fillStyle = 'rgba(0,0,0,.35)'; ctx.fillRect(r.x, r.y, r.w, r.h * 0.05);

    // A paint window, where the iPad's pen writes.
    const pw = { x: X(0.04), y: Y(0.1), w: r.w * 0.48, h: r.h * 0.54 }, tb = r.h * 0.045;
    ctx.fillStyle = '#2a2f45'; ctx.fillRect(pw.x, pw.y, pw.w, tb);
    ctx.fillStyle = '#f4f1ea'; ctx.fillRect(pw.x, pw.y + tb, pw.w, pw.h - tb);
    const ink = clamp((t - 2.2) / 2.6), fade = 1 - clamp((t - 14.3) / 0.6);
    if (ink > 0 && fade > 0) {
      ctx.strokeStyle = `rgba(30,102,245,${fade.toFixed(2)})`; ctx.lineWidth = Math.max(1, 2.6 * s); ctx.lineCap = 'round'; ctx.lineJoin = 'round';
      ctx.beginPath();
      const n = Math.floor(ink * (INK.length - 1));
      for (let i = 0; i <= n; i++) { const p = INK[i], x = pw.x + p[0] * pw.w, y = pw.y + tb + p[1] * (pw.h - tb); if (i) ctx.lineTo(x, y); else ctx.moveTo(x, y); }
      ctx.stroke();
    }

    // A game window, steered from the TV's controller.
    const gw = { x: X(0.56), y: Y(0.1), w: r.w * 0.4, h: r.h * 0.4 };
    ctx.fillStyle = '#2a2f45'; ctx.fillRect(gw.x, gw.y, gw.w, tb);
    ctx.fillStyle = '#05060c'; ctx.fillRect(gw.x, gw.y + tb, gw.w, gw.h - tb);
    ctx.fillStyle = '#c3c8d6';
    for (const [sx, sy, sp] of STARS) ctx.fillRect(gw.x + frac(sx - t * 0.12 * sp) * gw.w, gw.y + tb + sy * (gw.h - tb), Math.max(1, 1.6 * s), Math.max(1, 1.6 * s));
    const k = ease((t - 5) / 3), shipX = gw.x + gw.w * (0.15 + 0.65 * k), shipY = gw.y + tb + (gw.h - tb) * (0.5 + 0.28 * Math.sin(k * Math.PI * 2));
    ctx.fillStyle = GREEN; ctx.beginPath(); ctx.moveTo(shipX + 9 * s, shipY); ctx.lineTo(shipX - 6 * s, shipY - 6 * s); ctx.lineTo(shipX - 6 * s, shipY + 6 * s); ctx.closePath(); ctx.fill();

    // A call window with the iPhone's camera and the Android phone's microphone, then music.
    const cw = { x: X(0.56), y: Y(0.56), w: r.w * 0.4, h: r.h * 0.3 };
    const cam = on(t, 8, 11.1), mus = on(t, 11.1, 14.4);
    if (cam > 0) {
      ctx.globalAlpha = alpha * cam;
      ctx.fillStyle = '#2b3550'; ctx.fillRect(cw.x, cw.y, cw.w * 0.6, cw.h);
      ctx.fillStyle = '#8c9bc4';
      ctx.beginPath(); ctx.arc(cw.x + cw.w * 0.3, cw.y + cw.h * 0.42, cw.h * 0.18, 0, Math.PI * 2); ctx.fill();
      ctx.beginPath(); ctx.ellipse(cw.x + cw.w * 0.3, cw.y + cw.h * 1.02, cw.h * 0.36, cw.h * 0.3, 0, Math.PI, 0); ctx.fill();
      for (let i = 0; i < 6; i++) {
        const h = cw.h * (0.15 + 0.6 * Math.abs(Math.sin(t * 7 + i * 1.3)));
        ctx.fillStyle = GREEN; ctx.fillRect(cw.x + cw.w * (0.68 + i * 0.05), cw.y + cw.h - h, cw.w * 0.03, h);
      }
    }
    if (mus > 0) {
      ctx.globalAlpha = alpha * mus;
      ctx.fillStyle = '#1d2133'; ctx.fillRect(cw.x, cw.y, cw.w, cw.h);
      for (let i = 0; i < 12; i++) {
        const h = cw.h * (0.12 + 0.7 * Math.abs(Math.sin(t * 5 + i * 0.8) * Math.cos(t * 2.3 + i)));
        ctx.fillStyle = AMBER; ctx.fillRect(cw.x + cw.w * (0.06 + i * 0.075), cw.y + cw.h * 0.92 - h, cw.w * 0.045, h);
      }
    }
    ctx.globalAlpha = alpha;
    ctx.fillStyle = 'rgba(255,255,255,.12)'; rrect(X(0.3), Y(0.9), r.w * 0.4, r.h * 0.065, r.h * 0.02); ctx.fill();
    for (let i = 0; i < 6; i++) { ctx.fillStyle = [BLUE, GREEN, AMBER, '#cba6f7', '#fab387', '#94e2d5'][i]; ctx.fillRect(X(0.33 + i * 0.058), Y(0.915), r.w * 0.035, r.h * 0.035); }

    // The pointer follows the pen while it writes, and wanders otherwise.
    let cx = X(0.5 + 0.3 * Math.sin(t * 0.7)), cy = Y(0.5 + 0.2 * Math.sin(t * 1.1));
    if (t >= 2.2 && t < 4.8) { const p = INK[Math.floor(ink * (INK.length - 1))]; cx = pw.x + p[0] * pw.w; cy = pw.y + tb + p[1] * (pw.h - tb); }
    const z = Math.max(5, 14 * s);
    ctx.fillStyle = TEXT; ctx.strokeStyle = '#06060a'; ctx.lineWidth = Math.max(0.6, s);
    ctx.beginPath(); ctx.moveTo(cx, cy); ctx.lineTo(cx, cy + z); ctx.lineTo(cx + z * 0.28, cy + z * 0.74); ctx.lineTo(cx + z * 0.7, cy + z * 0.7); ctx.closePath(); ctx.fill(); ctx.stroke();
    ctx.restore();
  }

  // The desktop is 16:10; a screen of another shape shows it with bars.
  function fitIn(sr) {
    let w = sr.w, h = (w * 10) / 16;
    if (h > sr.h) { h = sr.h; w = (h * 16) / 10; }
    return { x: sr.x + (sr.w - w) / 2, y: sr.y + (sr.h - h) / 2, w, h };
  }

  let dpr = 1, g0 = performance.now(), T = 0, seen = true;
  function draw(t, g) {
    const W = cv.width, H = cv.height, L = Math.min(W / WIDE.W, H / WIDE.H) >= Math.min(W / NARROW.W, H / NARROW.H) ? WIDE : NARROW;
    const k = Math.min(W / L.W, H / L.H), ox = (W - L.W * k) / 2, oy = (H - L.H * k) / 2;
    ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.clearRect(0, 0, W, H);
    ctx.setTransform(k, 0, 0, k, ox, oy);
    const px = 1 / k * dpr, F = L.font;
    ctx.lineCap = 'round'; ctx.lineJoin = 'round';

    // Links, then what travels on them: frames out in blue, sound in amber, input back in green.
    L.dev.forEach((d, i) => {
      const up = ease((g - 0.25 - i * 0.3) / 0.5);
      d.up = up;
      ctx.strokeStyle = 'rgba(137,180,250,.22)'; ctx.lineWidth = 1.5 * px;
      ctx.beginPath(); d.path.forEach((p, j) => (j ? ctx.lineTo(p[0], p[1]) : ctx.moveTo(p[0], p[1]))); ctx.stroke();
      if (up < 1) continue_(d, up);
    });
    function continue_(d, up) {
      const head = along(d.path, up);
      const gl = ctx.createRadialGradient(head[0], head[1], 0, head[0], head[1], 14);
      gl.addColorStop(0, 'rgba(137,180,250,.9)'); gl.addColorStop(1, 'rgba(137,180,250,0)');
      ctx.fillStyle = gl; ctx.fillRect(head[0] - 14, head[1] - 14, 28, 28);
    }
    ctx.globalCompositeOperation = 'lighter';
    ctx.lineWidth = 3 * px;
    const sound = t >= 11 && t < 14;
    L.dev.forEach((d, i) => {
      if (d.up < 1) return;
      for (let n = 0; n < 6; n++) {
        const q = frac(t * 0.75 + n / 6 + i * 0.11), a = along(d.path, q), b = along(d.path, Math.max(0, q - 0.035));
        ctx.strokeStyle = sound && n % 2 ? 'rgba(249,226,175,.95)' : 'rgba(137,180,250,.85)';
        ctx.beginPath(); ctx.moveTo(b[0], b[1]); ctx.lineTo(a[0], a[1]); ctx.stroke();
      }
      const job = DO[d.id], act = on(t, job[1], job[2]);
      if (act > 0) {
        for (let n = 0; n < 4; n++) {
          const q = 1 - frac(t * 0.9 + n / 4), a = along(d.path, q), b = along(d.path, Math.min(1, q + 0.035));
          ctx.strokeStyle = `rgba(166,227,161,${(0.95 * act).toFixed(2)})`;
          ctx.beginPath(); ctx.moveTo(b[0], b[1]); ctx.lineTo(a[0], a[1]); ctx.stroke();
        }
      }
    });
    ctx.globalCompositeOperation = 'source-over';

    // The computer.
    const S = L.src;
    ctx.fillStyle = '#12141d'; ctx.strokeStyle = '#2a2e40'; ctx.lineWidth = 1.5 * px;
    rrect(S.x - 12, S.y - 12, S.w + 24, S.h + 24, 10); ctx.fill(); ctx.stroke();
    ctx.fillRect(L.neck[0], L.neck[1], L.neck[2], L.neck[3]);
    rrect(L.base[0], L.base[1], L.base[2], L.base[3], 4); ctx.fill(); ctx.stroke();
    desktop(S, t, 1);
    ctx.font = `400 ${F}px "JetBrains Mono", monospace`; ctx.textBaseline = 'middle';
    ctx.textAlign = 'left'; ctx.fillStyle = MUTED; ctx.fillText('your computer', L.label[0], L.label[1]);
    ctx.textAlign = 'center'; ctx.fillStyle = '#5d6273'; ctx.fillText('Windows · Mac · Linux', L.os[0], L.os[1]);

    // The screens it reaches.
    L.dev.forEach((d) => {
      const f = d.f, sr = { x: f.x + d.inset[0], y: f.y + d.inset[1], w: f.w - d.inset[0] * 2, h: f.h - d.inset[1] * 2 };
      const job = DO[d.id], act = on(t, job[1], job[2]);
      if (d.legs) {
        ctx.strokeStyle = '#2a2e40'; ctx.lineWidth = 4;
        ctx.beginPath(); ctx.moveTo(f.x + f.w * 0.12, f.y + f.h); ctx.lineTo(f.x + f.w * 0.08, f.y + f.h + 18); ctx.moveTo(f.x + f.w * 0.88, f.y + f.h); ctx.lineTo(f.x + f.w * 0.92, f.y + f.h + 18); ctx.stroke();
      }
      ctx.fillStyle = '#12141d'; ctx.strokeStyle = act > 0 ? `rgba(166,227,161,${(0.3 + 0.7 * act).toFixed(2)})` : '#2a2e40'; ctx.lineWidth = (1.5 + act) * px;
      rrect(f.x, f.y, f.w, f.h, d.r); ctx.fill(); ctx.stroke();
      ctx.fillStyle = '#000'; ctx.fillRect(sr.x, sr.y, sr.w, sr.h);
      desktop(fitIn(sr), t, d.up);
      if (d.id === 'ipad' && t >= 2.2 && t < 4.8) {
        const r = fitIn(sr), pw = { x: r.x + r.w * 0.04, y: r.y + r.h * 0.1, w: r.w * 0.48, h: r.h * 0.54 }, tb = r.h * 0.045;
        const p = INK[Math.floor(clamp((t - 2.2) / 2.6) * (INK.length - 1))], x = pw.x + p[0] * pw.w, y = pw.y + tb + p[1] * (pw.h - tb);
        ctx.strokeStyle = TEXT; ctx.lineWidth = 5; ctx.beginPath(); ctx.moveTo(x, y); ctx.lineTo(x + 34, y - 52); ctx.stroke();
      }
      ctx.font = `400 ${Math.round(F * 0.85)}px "JetBrains Mono", monospace`; ctx.textBaseline = 'middle'; ctx.textAlign = 'left';
      const lw = ctx.measureText(d.name).width + 14;
      ctx.fillStyle = 'rgba(6,6,10,.82)'; rrect(sr.x + 6, sr.y + 6, lw, F * 1.4, F * 0.7); ctx.fill();
      ctx.fillStyle = TEXT; ctx.fillText(d.name, sr.x + 13, sr.y + 6 + F * 0.7);
      if (act > 0) {
        const tw = ctx.measureText(job[0]).width + 14;
        ctx.globalAlpha = act;
        ctx.fillStyle = GREEN; rrect(sr.x + sr.w - tw - 6, sr.y + sr.h - F * 1.4 - 6, tw, F * 1.4, F * 0.7); ctx.fill();
        ctx.fillStyle = '#06060a'; ctx.fillText(job[0], sr.x + sr.w - tw + 1, sr.y + sr.h - F * 0.7 - 6);
        ctx.globalAlpha = 1;
      }
      if (sound && d.up >= 1) {
        const cx = f.x + f.w + 10, cy = f.y + f.h / 2;
        for (let n = 0; n < 3; n++) {
          const q = frac(t * 1.2 + n / 3);
          ctx.strokeStyle = `rgba(249,226,175,${(0.9 * (1 - q)).toFixed(2)})`; ctx.lineWidth = 2.5;
          ctx.beginPath(); ctx.arc(cx, cy, 6 + q * 26, -0.6, 0.6); ctx.stroke();
        }
      }
    });

    // What goes back and forth, lit while it happens.
    ctx.font = `600 ${F}px "JetBrains Mono", monospace`; ctx.textAlign = 'left'; ctx.textBaseline = 'middle';
    let fx = L.feats.x, fy = L.feats.y;
    for (const [name, a, b] of FEATS) {
      const w = ctx.measureText(name).width + 22, lit = on(t, a, b);
      if (fx + w > L.feats.x + L.feats.wrap) { fx = L.feats.x; fy += F * 2.3; }
      ctx.strokeStyle = lit > 0 ? (name === 'sound' ? AMBER : GREEN) : '#2a2e40'; ctx.lineWidth = 1.5 * px;
      ctx.fillStyle = lit > 0 ? (name === 'sound' ? `rgba(249,226,175,${(0.18 * lit).toFixed(2)})` : `rgba(166,227,161,${(0.18 * lit).toFixed(2)})`) : 'transparent';
      rrect(fx, fy - F * 0.85, w, F * 1.7, F * 0.85); ctx.fill(); ctx.stroke();
      ctx.fillStyle = lit > 0 ? TEXT : MUTED; ctx.fillText(name, fx + 11, fy);
      fx += w + 10;
    }
    const [lx, ly, al] = L.lock;
    ctx.font = `400 ${F}px "JetBrains Mono", monospace`; ctx.textAlign = al; ctx.fillStyle = MUTED;
    const msg = 'direct · encrypted end to end · no accounts', mw = ctx.measureText(msg).width;
    ctx.fillText(msg, lx, ly);
    const kx = (al === 'right' ? lx - mw : lx - mw / 2) - F * 1.3;
    ctx.strokeStyle = GREEN; ctx.fillStyle = GREEN; ctx.lineWidth = 2;
    ctx.beginPath(); ctx.arc(kx + F * 0.4, ly - F * 0.15, F * 0.28, Math.PI, 0); ctx.stroke();
    ctx.fillRect(kx, ly - F * 0.15, F * 0.8, F * 0.6);
  }

  function fit() {
    const r = cv.getBoundingClientRect();
    dpr = Math.min(devicePixelRatio || 1, 2);
    cv.width = Math.max(1, Math.round(r.width * dpr));
    cv.height = Math.max(1, Math.round(r.height * dpr));
    draw(calm ? 9.5 : T % LOOP, calm ? 99 : (performance.now() - g0) / 1000);
  }
  fit();
  if ('ResizeObserver' in window) new ResizeObserver(fit).observe(cv);
  if (document.fonts) document.fonts.ready.then(() => { if (calm) draw(9.5, 99); });
  if (calm) return;
  if ('IntersectionObserver' in window) new IntersectionObserver(([e]) => { seen = e.isIntersecting; if (seen && T === 0) g0 = performance.now(); }).observe(cv);
  let last = performance.now();
  const step = (now) => {
    const dt = Math.min(0.05, Math.max(0, (now - last) / 1000));
    last = now;
    if (seen && !document.hidden) { T += dt; draw(T % LOOP, (now - g0) / 1000); }
    requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
})();

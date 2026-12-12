// The same travelling, mirrored curves as the native recording pill.
window.DipperWaveform = (root) => {
  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d");
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  root.append(canvas);
  let frame = null;
  let target = 0;
  let level = 0;
  let previous = 0;

  function draw(now) {
    const dt = Math.min(80, now - previous);
    previous = now;
    level += (target - level) * (1 - Math.exp(-dt / (target > level ? 40 : 125)));
    const width = root.clientWidth;
    const height = root.clientHeight;
    const scale = window.devicePixelRatio || 1;
    const w = Math.round(width * scale);
    const h = Math.round(height * scale);
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    ctx.setTransform(scale, 0, 0, scale, 0, 0);
    ctx.clearRect(0, 0, width, height);
    const gradient = ctx.createLinearGradient(0, 0, width, 0);
    gradient.addColorStop(0, "#15dfcf00");
    gradient.addColorStop(0.2, "#15dfcf");
    gradient.addColorStop(0.55, "#89a6ff");
    gradient.addColorStop(0.8, "#ca91ff");
    gradient.addColorStop(1, "#ca91ff00");
    ctx.strokeStyle = gradient;
    ctx.lineWidth = 1.4;
    const phase = reduced.matches ? 0 : now * 0.005;
    for (const strand of [-1, -0.75, -0.5, -0.25, 0.25, 0.5, 0.75, 1]) {
      ctx.globalAlpha = 0.25 + 0.75 * Math.abs(strand);
      ctx.beginPath();
      for (let i = 0; i <= 160; i++) {
        const x = i / 160;
        const y = Math.sin(Math.PI * x) ** 2 * Math.sin(6 * Math.PI * x - phase);
        ctx.lineTo(x * width, height * (0.5 + strand * (0.055 + level * 0.42) * y));
      }
      ctx.stroke();
    }
    frame = requestAnimationFrame(draw);
  }

  return {
    setLevel(value) {
      target = Number.isFinite(value) ? Math.min(1, Math.max(0, value)) : 0;
    },
    setActive(active) {
      if (active && frame === null) {
        previous = performance.now();
        frame = requestAnimationFrame(draw);
      } else if (!active) {
        cancelAnimationFrame(frame);
        frame = null;
        target = level = 0;
      }
    },
  };
};

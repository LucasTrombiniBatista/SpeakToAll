// Pílula de gravação. Só exibe: quem grava é o Rust, que manda os comandos (start, stop, cancel, lock,
// transcribing, done, error) e os níveis do microfone pelo evento `audio:level`. Os bipes ficam aqui (Web Audio).
const { drawBars, fmtClock, SAMPLE_RATE } = window.staAudio;
const $ = (id) => document.getElementById(id);

let levels = [];
let t0 = 0;
let raf = 0;
let hideTimer = 0;
let opts = { sounds: true };
// Padrão em português; o main manda os rótulos no idioma da interface com cada comando.
let labels = { opening: 'Abrindo microfone…', transcribing: 'Transcrevendo…', done: 'Inserido', error: 'Algo deu errado', locked: 'TRAVADO' };

// Um AudioContext só para os bipes: criar um por ditado atrasaria o primeiro bipe.
let audioCtx = null;
function audio() {
  audioCtx = audioCtx || new AudioContext({ sampleRate: SAMPLE_RATE });
  if (audioCtx.state === 'suspended') audioCtx.resume();
  return audioCtx;
}

function beep(freq, dur = 0.08) {
  if (!opts.sounds) return;
  const ctx = audio();
  const osc = ctx.createOscillator();
  const gain = ctx.createGain();
  osc.frequency.value = freq;
  gain.gain.setValueAtTime(0.08, ctx.currentTime);
  gain.gain.exponentialRampToValueAtTime(0.0001, ctx.currentTime + dur);
  osc.connect(gain).connect(ctx.destination);
  osc.start(); osc.stop(ctx.currentTime + dur);
}

function setState(state, label = '') {
  clearTimeout(hideTimer);
  $('bubble').classList.add('show');
  const rec = state === 'recording';
  $('i-rec').hidden = !rec;
  $('levels').hidden = !rec;
  $('time').hidden = !rec;
  $('i-spin').hidden = state !== 'transcribing' && state !== 'opening';
  $('i-ok').hidden = state !== 'done';
  $('i-err').hidden = state !== 'error';
  $('label').hidden = rec;
  $('label').textContent = label || { opening: labels.opening, transcribing: labels.transcribing, done: labels.done, error: labels.error }[state] || '';
  if (!rec) $('lock').hidden = true;
  if (state === 'done' || state === 'error') hideTimer = setTimeout(hide, state === 'done' ? 1000 : 2400);
}

function hide() {
  $('bubble').classList.remove('show');
  // Só esconde a janela se nenhum comando novo mostrou a pílula de novo nesse meio tempo.
  setTimeout(() => { if (!$('bubble').classList.contains('show') && window.wp.hide) window.wp.hide(); }, 180);
}

function draw() {
  drawBars($('levels'), levels, '#FFFFFF', { bw: 3, gap: 3, n: 20 });
  $('time').textContent = fmtClock(performance.now() - t0, true);
  raf = requestAnimationFrame(draw);
}

let previewTimer = 0;
function start(cmd) {
  opts = { ...opts, sounds: cmd.sounds };
  clearInterval(previewTimer);
  cancelAnimationFrame(raf);
  levels = [];
  // O microfone ainda está abrindo (pode levar segundos): só o aviso, sem bipe nem onda.
  if (cmd.opening) return setState('opening');
  setState('recording');
  beep(880);
  t0 = performance.now();
  draw();
  if (cmd.preview) {
    // Pré-visualização das Configurações: sem microfone, inventa os níveis e some sozinha.
    previewTimer = setInterval(() => levels.push(Math.random() * 0.12), 128);
    hideTimer = setTimeout(() => { clearInterval(previewTimer); hide(); }, 4000);
  }
}

function onCommand(cmd) {
  if (cmd.labels) { labels = cmd.labels; $('lock').textContent = labels.locked; }
  if (cmd.type !== 'start') clearInterval(previewTimer);
  switch (cmd.type) {
    case 'start': case 'recording': return start(cmd);
    case 'stop': cancelAnimationFrame(raf); beep(660); return;
    case 'cancel': cancelAnimationFrame(raf); return hide();
    case 'lock': $('lock').hidden = false; return;
    case 'transcribing': cancelAnimationFrame(raf); return setState('transcribing');
    case 'done': cancelAnimationFrame(raf); return setState('done');
    case 'error': cancelAnimationFrame(raf); return setState('error', cmd.message);
  }
}

if (window.wp.isMock) {
  // No navegador: ?preview=recording|transcribing|done simula a pílula.
  window.wp.hide = () => {};
  const preview = new URLSearchParams(location.search).get('preview') || 'recording';
  if (preview === 'recording') {
    setState('recording');
    t0 = performance.now();
    setInterval(() => levels.push(Math.random() * 0.12), 60);
    draw();
  } else setState(preview);
} else {
  window.wp.onCommand(onCommand);
  window.wp.onLevel((lv) => { levels.push(lv); });
}

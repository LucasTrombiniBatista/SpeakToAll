const api = window.wp;
const { fmtClock, fileToWav, createRecorder, openMic } = window.staAudio;
const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

/* ---------- lobby de abertura: logo se monta enquanto o app carrega ---------- */
// O renderer só carrega em arranque a frio (fechar esconde no tray), então o lobby aparece
// em todo arranque e nunca ao reabrir do tray. Sai quando a montagem (3,5 s) terminou e o
// init acabou; teto de 6 s. Clique ou tecla pula e corta o jingle.
function startLobby() {
  const el = $('#splash');
  if (matchMedia('(prefers-reduced-motion: reduce)').matches) { el.remove(); return { finish() {} }; }
  el.hidden = false;
  const jingle = window.staJingle?.play();
  let gone = false;
  const leave = (skipped) => {
    if (gone) return;
    gone = true;
    if (skipped) jingle?.stop();
    el.classList.add('out');
  };
  el.addEventListener('animationend', (e) => { if (e.animationName === 'lobby-out') el.remove(); });
  el.addEventListener('click', () => leave(true));
  addEventListener('keydown', () => leave(true), { once: true });
  const assembled = new Promise((r) => setTimeout(r, 3500));
  setTimeout(() => leave(false), 6000);
  return { finish: () => assembled.then(() => leave(false)) };
}
const lobby = startLobby();

const sourceLabel = (src) => ({ dictation: t('js.src-dictation', {}, 'DITADO'), import: t('js.src-import', {}, 'IMPORTADA'), meeting: t('js.src-meeting', {}, 'REUNIÃO') })[src];
let settings = {};
let dict = {};
// Locale das datas acompanha o idioma da interface.
const locale = () => (settings.uiLanguage === 'en' ? 'en-US' : 'pt-BR');

/* ---------- utilidades ---------- */
function t(key, vars = {}, fallback = '') {
  let s = dict[key] ?? fallback;
  for (const [k, v] of Object.entries(vars)) s = s.replaceAll(`{${k}}`, v);
  return s;
}

function applyI18n() {
  $$('[data-i18n]').forEach((el) => { if (dict[el.dataset.i18n]) el.textContent = dict[el.dataset.i18n]; });
  $$('[data-i18n-placeholder]').forEach((el) => { if (dict[el.dataset.i18nPlaceholder]) el.placeholder = dict[el.dataset.i18nPlaceholder]; });
  // Só HTML dos nossos dicionários (kbd/br/span), nunca texto de terceiros.
  $$('[data-i18n-html]').forEach((el) => { if (dict[el.dataset.i18nHtml]) el.innerHTML = dict[el.dataset.i18nHtml]; });
  $$('[data-i18n-title]').forEach((el) => { if (dict[el.dataset.i18nTitle]) el.title = dict[el.dataset.i18nTitle]; });
  $$('[data-i18n-aria]').forEach((el) => { if (dict[el.dataset.i18nAria]) el.setAttribute('aria-label', dict[el.dataset.i18nAria]); });
  document.documentElement.lang = settings.uiLanguage || 'pt-BR';
}

let toastTimer;
function toast(msg) {
  const el = $('#toast');
  el.textContent = msg; el.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (el.hidden = true), 2200);
}

function fmtDate(ts) {
  const d = new Date(ts);
  const sameDay = d.toDateString() === new Date().toDateString();
  return sameDay
    ? d.toLocaleTimeString(locale(), { hour: '2-digit', minute: '2-digit' })
    : d.toLocaleDateString(locale(), { day: '2-digit', month: 'short' });
}

function dayGroup(ts) {
  const d = new Date(ts); d.setHours(0, 0, 0, 0);
  const today = new Date(); today.setHours(0, 0, 0, 0);
  const diff = (today - d) / 86400000;
  if (diff === 0) return t('js.today', {}, 'Hoje');
  if (diff === 1) return t('js.yesterday', {}, 'Ontem');
  return d.toLocaleDateString(locale(), { day: '2-digit', month: 'long' });
}

const drawBars = (canvas, levels, color) => window.staAudio.drawBars(canvas, levels, color, { bw: 4, gap: 3, minH: 4 });

/* ---------- navegação ---------- */
// Só a view que entra anima (opacity/transform, sem layout); a que sai some na hora.
let currentView = null;
function showView(name, { animate = true } = {}) {
  if (name === currentView) return;
  currentView = name;
  $$('.nav button').forEach((b) => (b.dataset.view === name ? b.setAttribute('aria-current', 'page') : b.removeAttribute('aria-current')));
  $$('.view').forEach((v) => {
    v.hidden = v.dataset.view !== name;
    v.classList.remove('view-enter');
    if (!v.hidden && animate) { void v.offsetWidth; v.classList.add('view-enter'); }
  });
}
$$('.view').forEach((v) => v.addEventListener('animationend', (e) => { if (e.target === v) v.classList.remove('view-enter'); }));
$$('.nav button').forEach((b) => b.addEventListener('click', () => showView(b.dataset.view)));

/* ---------- tema e status do motor ---------- */
function applyTheme() {
  if (settings.theme === 'system') document.documentElement.removeAttribute('data-theme');
  else document.documentElement.dataset.theme = settings.theme;
}

/* ---------- barra de título (só Tauri) ---------- */
// No Tauri a janela abre sem decoração (`decorations: false`): os botões de minimizar,
// maximizar/restaurar e fechar são os desta faixa. No Electron a classe nunca entra e os
// botões continuam escondidos, com os nativos no titleBarOverlay.
function setupTauriWindow() {
  document.documentElement.classList.add('tauri');
  const bar = $('.titlebar');
  const warn = (action) => (error) => console.warn(`[wp-tauri] ${action} falhou`, error);

  const syncMaximized = async () => {
    try {
      const maximized = await api.windowIsMaximized();
      bar.classList.toggle('maximized', maximized);
      // O mesmo botão vira "Restaurar" quando a janela está maximizada. Atualiza as chaves
      // de i18n junto, para o próximo applyI18n (troca de idioma) já sair com o texto certo.
      const key = maximized ? 'attr.restaurar' : 'attr.maximizar';
      const label = t(key, {}, maximized ? 'Restaurar' : 'Maximizar');
      const button = $('#tb-max');
      button.dataset.i18nAria = key;
      button.dataset.i18nTitle = key;
      button.setAttribute('aria-label', label);
      button.title = label;
    } catch (error) { console.warn('[wp-tauri] estado de maximizado falhou', error); }
  };

  // Diferença intencional em relação ao Electron: lá o F11 alterna a tela cheia sem mudar a
  // preferência salva e o Esc não sai da tela cheia. Aqui o Esc também sai e, ao deixar a tela
  // cheia com `windowMode` salvo em `fullscreen`, gravamos `windowed` para a janela não abrir
  // em tela cheia na próxima vez.
  // O estado é lido pelo evento, não pelo retorno do comando: o Rust só emite
  // `window:fullscreen` depois que a janela realmente mudou de estado.
  api.on('window:fullscreen', (on) => {
    if (on || settings.windowMode !== 'fullscreen') return;
    saveSetting('windowMode', 'windowed').catch(warn('salvar modo de janela'));
  });
  const toggleFullscreen = () => api.windowToggleFullscreen().catch(warn('alternar tela cheia'));

  // F11 alterna e Esc sai quando está em tela cheia. Durante a captura de atalho as teclas
  // pertencem ao `swallowKey`/hook: ignorar aqui evita que F11 ou Esc mexam na janela no meio
  // da captura.
  addEventListener('keydown', (e) => {
    if (capturingHotkey) return;
    if (e.key === 'F11') {
      if (e.repeat) return;
      e.preventDefault();
      toggleFullscreen();
    } else if (e.key === 'Escape' && document.body.classList.contains('fullscreen')) {
      e.preventDefault();
      toggleFullscreen();
    }
  }, true);

  $('#tb-min').addEventListener('click', () => api.windowMinimize().catch(warn('minimizar')));
  $('#tb-max').addEventListener('click', () => api.windowToggleMaximize().then(syncMaximized).catch(warn('maximizar')));
  $('#tb-close').addEventListener('click', () => api.windowClose().catch(warn('fechar')));
  // Maximizar/restaurar não tem evento próprio no Tauri: o resize cobre o botão, o duplo
  // clique na faixa arrastável e o arrastar para as bordas da tela.
  addEventListener('resize', syncMaximized);
  syncMaximized();
  // Tela cheia inicial não gera evento (a interface ainda não tinha carregado).
  api.windowIsFullscreen().then((on) => document.body.classList.toggle('fullscreen', !!on)).catch(warn('estado de tela cheia'));
}

function renderEngine(st) {
  const pill = $('#engine-status .pill');
  pill.classList.toggle('ok', !!st.ready);
  $('#engine-label').textContent = st.ready ? (st.model || '').replace(/-q5_0$/, '') : st.installed ? t('js.engine-starting', {}, 'iniciando…') : t('js.engine-none', {}, 'sem motor');
  $('#set-engine-info').textContent = st.ready ? `faster-whisper · ${st.model}` : t('js.engine-not-installed', {}, 'não instalado');
}
$('#engine-status').addEventListener('click', () => showView('settings'));

function renderHotkey() {
  $$('.hk, #hint-hotkey, #set-hotkey-label').forEach((el) => (el.textContent = settings.hotkey));
}

/* ---------- notas ---------- */
let notes = [];
let currentId = null;
let filter = 'all';

async function loadNotes() {
  notes = await api.listNotes();
  $('#notes-count').textContent = notes.length || '';
  renderList();
  if (currentId && !notes.some((n) => n.id === currentId)) openNote(null);
}

function renderList() {
  const q = $('#notes-search').value.trim().toLowerCase();
  const items = notes.filter((n) =>
    (filter === 'all' || n.source === filter) &&
    (!q || n.title.toLowerCase().includes(q) || n.text.toLowerCase().includes(q)));
  const ul = $('#notes-ul');
  ul.replaceChildren();
  if (!items.length) {
    ul.innerHTML = `<li class="list-empty">${q ? t('js.nothing-found', {}, 'Nada encontrado.') : t('js.no-notes', {}, 'Nenhuma nota ainda.')}</li>`;
    return;
  }
  let lastGroup = '';
  for (const n of items) {
    const g = dayGroup(n.createdAt);
    if (g !== lastGroup) {
      const h = document.createElement('li');
      h.className = 'list-group eyebrow'; h.textContent = g;
      ul.append(h); lastGroup = g;
    }
    const li = document.createElement('li');
    const b = document.createElement('button');
    b.setAttribute('aria-selected', n.id === currentId);
    b.innerHTML = `<span class="t"></span><span class="d mono">${fmtDate(n.createdAt)}</span><span class="p"></span>
      <span class="src"><span class="mono muted">${sourceLabel(n.source)} · ${fmtClock(n.durationMs)}</span></span>`;
    $('.t', b).textContent = n.title;
    $('.p', b).textContent = n.text;
    b.addEventListener('click', () => openNote(n.id));
    li.append(b); ul.append(li);
  }
}

$('#notes-search').addEventListener('input', renderList);
$$('#notes-filter button').forEach((b) => b.addEventListener('click', () => {
  filter = b.dataset.source;
  $$('#notes-filter button').forEach((x) => x.setAttribute('aria-pressed', x === b));
  renderList();
}));

async function openNote(id) {
  currentId = id;
  renderList();
  $('#ai-panel').hidden = true;
  if (!id) { $('#note').hidden = true; $('#note-empty').hidden = false; return; }
  const n = await api.getNote(id);
  $('#note-empty').hidden = true;
  $('#note').hidden = false;
  $('#note-source').textContent = sourceLabel(n.source);
  $('#note-date').textContent = new Date(n.createdAt).toLocaleString(locale(), { dateStyle: 'medium', timeStyle: 'short' });
  $('#note-duration').textContent = fmtClock(n.durationMs, true);
  $('#note-title').value = n.title;
  $('#note-text').value = n.text;
  renderSummary(n.summary);
  renderObsidianSent(n.obsidianPath);
  const segs = n.segments || [];
  $('#note-tabs').hidden = !segs.length;
  $('#note-segments').replaceChildren(...segs.map((s) => {
    const li = document.createElement('li');
    li.innerHTML = `<span class="mono">${fmtClock(s.t0, true)}</span><span></span>`;
    li.lastChild.textContent = s.text;
    return li;
  }));
  setNoteTab('text');
}

function renderSummary(summary) {
  $('#note-summary').hidden = !summary;
  $('#note-summary-text').textContent = summary || '';
}

function setNoteTab(tab) {
  $$('#note-tabs button').forEach((b) => b.setAttribute('aria-pressed', b.dataset.tab === tab));
  $('#note-text').hidden = tab !== 'text';
  $('#note-segments').hidden = tab !== 'segments';
}
$$('#note-tabs button').forEach((b) => b.addEventListener('click', () => setNoteTab(b.dataset.tab)));

let saveTimer;
function scheduleSave(patch) {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(async () => {
    await api.updateNote(currentId, patch);
    const n = notes.find((x) => x.id === currentId);
    if (n) Object.assign(n, patch);
    renderList();
  }, 400);
}
$('#note-title').addEventListener('input', (e) => scheduleSave({ title: e.target.value }));
$('#note-text').addEventListener('input', (e) => scheduleSave({ text: e.target.value }));

$('#note-copy').addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText($('#note-text').value);
    toast(t('js.copied', {}, 'Copiado'));
  } catch {
    toast(t('js.copy-failed', {}, 'Não foi possível copiar'));
  }
});
$('#note-export-btn').addEventListener('click', (e) => { e.stopPropagation(); $('#note-export-menu').hidden ^= 1; });
document.addEventListener('click', () => ($('#note-export-menu').hidden = true));
$$('#note-export-menu button').forEach((b) => b.addEventListener('click', async () => {
  await api.exportNote(currentId, b.dataset.fmt);
  toast(t('js.exported', { fmt: b.dataset.fmt }, 'Exportado como .{fmt}'));
}));
$('#note-delete').addEventListener('click', async () => {
  if (!confirm(t('js.delete-note', {}, 'Excluir esta nota?'))) return;
  await api.deleteNote(currentId);
  currentId = null;
  await loadNotes();
  openNote(null);
});

/* ---------- IA ---------- */
let chatHistory = [];
let aiBubble = null;

$('#note-ai').addEventListener('click', () => {
  const p = $('#ai-panel');
  p.hidden = !p.hidden;
  $('#ai-model').textContent = settings.aiModel;
  if (!p.hidden) { chatHistory = []; $('#ai-messages').replaceChildren(); $('#ai-input').focus(); }
});
$('#ai-close').addEventListener('click', () => ($('#ai-panel').hidden = true));
$('#ai-summarize').addEventListener('click', async (e) => {
  const btn = e.currentTarget;
  btn.disabled = true; btn.textContent = t('js.summarizing', {}, 'Resumindo…');
  try {
    const { title, summary } = await api.summarize(currentId);
    $('#note-title').value = title;
    renderSummary(summary);
    await loadNotes();
  } catch (err) {
    toast(t('js.ai-unavailable', { msg: err.message }, 'IA indisponível: {msg}'));
  } finally {
    btn.disabled = false; btn.textContent = t('notas.gerar-resumo-e-titulo', {}, 'Gerar resumo e título');
  }
});

function addMsg(role, text) {
  const el = document.createElement('div');
  el.className = `msg ${role}`; el.textContent = text;
  $('#ai-messages').append(el);
  el.scrollIntoView({ block: 'end' });
  return el;
}
$('#ai-form').addEventListener('submit', (e) => {
  e.preventDefault();
  const q = $('#ai-input').value.trim();
  if (!q || aiBubble) return;
  $('#ai-input').value = '';
  addMsg('user', q);
  chatHistory.push({ role: 'user', content: q });
  aiBubble = addMsg('ai', '…');
  aiBubble.dataset.empty = '1';
  api.chat(currentId, chatHistory);
});
api.on('ai:chunk', ({ delta, done }) => {
  if (!aiBubble) return;
  if (delta) {
    if (aiBubble.dataset.empty) { aiBubble.textContent = ''; delete aiBubble.dataset.empty; }
    aiBubble.textContent += delta;
    aiBubble.scrollIntoView({ block: 'end' });
  }
  if (done) { chatHistory.push({ role: 'assistant', content: aiBubble.textContent }); aiBubble = null; }
});

/* ---------- jobs (importar / reunião) ---------- */
const jobEls = new Map();

function renderJob(job, container) {
  let el = jobEls.get(job.id);
  if (!el) {
    el = document.createElement('div');
    el.className = 'job card';
    el.innerHTML = `<div class="job-top"><strong></strong><span class="pill"></span><span class="mono muted pct"></span></div>
      <div class="progress"><i></i></div><div class="job-segs"></div>`;
    $('strong', el).textContent = job.name;
    (container || $('#jobs')).prepend(el);
    jobEls.set(job.id, el);
  }
  const pill = $('.pill', el);
  pill.className = `pill ${job.status === 'done' ? 'ok' : job.status === 'running' ? 'cobalt' : ''}`;
  pill.innerHTML = `<span class="dot"></span>${{ queued: t('js.job-queued', {}, 'NA FILA'), running: t('js.job-running', {}, 'TRANSCREVENDO'), done: t('js.job-done', {}, 'CONCLUÍDO'), error: t('js.job-error', {}, 'ERRO') }[job.status]}`;
  $('.pct', el).textContent = `${Math.round(job.progress)}%`;
  $('.progress i', el).style.width = `${job.progress}%`;
  const segs = $('.job-segs', el);
  segs.replaceChildren(...job.segments.map((s) => {
    const d = document.createElement('div');
    d.innerHTML = `<span class="mono">${fmtClock(s.t0)}</span><span></span>`;
    d.lastChild.textContent = s.text;
    return d;
  }));
  segs.scrollTop = segs.scrollHeight;
  if (job.status === 'done' && !el.dataset.linked) {
    el.dataset.linked = '1';
    const open = document.createElement('button');
    open.className = 'btn btn-sm'; open.textContent = t('js.open-note', {}, 'Abrir nota');
    open.addEventListener('click', () => { showView('notes'); openNote(job.id); });
    $('.job-top', el).append(open);
  }
}
api.on('jobs:update', (job) => renderJob(job));

async function importFiles(files) {
  for (const f of files) {
    try {
      const { wav, durationMs } = await fileToWav(f);
      const id = await api.transcribeFile(f.name, wav, durationMs);
      if (id && !jobEls.has(id)) renderJob({ id, name: f.name, status: 'queued', progress: 0, segments: [] });
    } catch (err) {
      toast(t('js.read-failed', { name: f.name }, 'Não foi possível ler {name}'));
    }
  }
}
const dz = $('#dropzone');
if (api.isTauri) {
  // No Tauri o Rust decodifica o arquivo (mp3, m4a, wav, ogg, flac): o renderer só manda o caminho e
  // recebe o id da nota. O áudio não passa pela ponte e o WebView2 não precisa decodificar nada.
  const showImported = (results) => {
    for (const r of results || []) {
      if (r.id) { if (!jobEls.has(r.id)) renderJob({ id: r.id, name: r.name, status: 'queued', progress: 0, segments: [] }); }
      else toast(`${t('js.read-failed', { name: r.name }, 'Não foi possível ler {name}')}: ${r.error}`);
    }
  };
  const importWith = async (run) => {
    toast(t('js.reading-audio', {}, 'Lendo o áudio…'));
    try { showImported(await run()); } catch (err) { toast(errMsg(err)); }
  };
  // O clique abre o diálogo nativo (o <input type=file> do WebView2 não dá o caminho do arquivo).
  dz.addEventListener('click', (e) => { e.preventDefault(); importWith(() => api.pickAudioFiles()); });
  // O arraste é tratado pelo Tauri antes do HTML: chega como evento com os caminhos.
  api.onFilesDropped({
    enter: () => dz.classList.add('over'),
    leave: () => dz.classList.remove('over'),
    drop: (paths) => { dz.classList.remove('over'); if (paths.length && !$('[data-view="import"]').hidden) importWith(() => api.importAudioPaths(paths)); },
  });
} else {
  $('#file-input').addEventListener('change', (e) => { importFiles([...e.target.files]); e.target.value = ''; });
  dz.addEventListener('dragover', (e) => { e.preventDefault(); dz.classList.add('over'); });
  dz.addEventListener('dragleave', () => dz.classList.remove('over'));
  dz.addEventListener('drop', (e) => { e.preventDefault(); dz.classList.remove('over'); importFiles([...e.dataTransfer.files]); });
}

/* ---------- reunião ---------- */
const MEETING_LIMIT_MS = 4 * 3600 * 1000;
let meeting = null;

function setMeetingUi(live) {
  $('#meeting').classList.toggle('live', live);
  $('#nav-rec').hidden = !live;
  const st = $('#meeting-state');
  st.className = `pill ${live ? 'onair' : ''}`;
  st.lastChild.textContent = live ? 'ON AIR' : t('reuniao.pronto', {}, 'PRONTO');
  const btn = $('#meeting-btn');
  btn.className = `btn btn-lg ${live ? 'btn-onair' : 'btn-ink'}`;
  btn.textContent = live ? t('js.stop-transcribe', {}, 'Parar e transcrever') : t('reuniao.iniciar-gravacao', {}, 'Iniciar gravação');
  $('#meeting-mic').disabled = live;
}

// Relógio e barras da reunião, iguais nos dois caminhos. `levels` recebe um RMS por bloco de 128 ms.
function runMeetingClock(levels, elapsedMs = 0) {
  const t0 = performance.now() - elapsedMs;
  const tick = () => {
    const el = performance.now() - t0;
    $('#meeting-clock').textContent = fmtClock(el).padStart(8, '00:');
    drawBars($('#meeting-wave'), levels, '#FF3B30');
    if (el >= MEETING_LIMIT_MS) return stopMeeting();
    meeting.timer = requestAnimationFrame(tick);
  };
  tick();
}

async function startMeeting() {
  if (api.isTauri) return startMeetingNative();
  const streams = [];
  try {
    const display = await navigator.mediaDevices.getDisplayMedia({ video: true, audio: true });
    display.getVideoTracks().forEach((tr) => tr.stop());
    if (display.getAudioTracks().length) streams.push(new MediaStream(display.getAudioTracks()));
  } catch {}
  if ($('#meeting-mic').checked) {
    try { streams.push((await openMic(settings.micDevice, { processing: false })).stream); } catch {}
  }
  if (!streams.length) return toast(t('js.no-audio-source', {}, 'Nenhuma fonte de áudio disponível'));

  const levels = [];
  const rec = await createRecorder(streams, (lv) => levels.push(lv));
  meeting = { rec, timer: null };
  setMeetingUi(true);
  runMeetingClock(levels);
}

// Tauri: som do sistema e microfone são capturados pelo Rust (o WebView2 não entrega o áudio do sistema).
async function startMeetingNative() {
  const levels = [];
  const off = api.on('audio:level', ({ source, level }) => { if (source === 'meeting') levels.push(level); });
  try {
    const started = await api.meetingStart({ mic: $('#meeting-mic').checked });
    if (started.alreadyRunning) { off(); return resumeMeetingNative(started.elapsedMs); }
    if (started.micFellBack) toast(t('js.mic-fallback', {}, 'Microfone escolhido não encontrado. Usando o padrão do sistema.'));
  } catch (err) {
    off();
    return toast(errMsg(err));
  }
  meeting = { native: true, off, timer: null };
  setMeetingUi(true);
  runMeetingClock(levels);
}

// A janela recarregou no meio de uma reunião: o Rust continua gravando, então volta ao modo ao vivo.
async function resumeMeetingNative(elapsedMs) {
  if (meeting) return;
  const levels = [];
  const off = api.on('audio:level', ({ source, level }) => { if (source === 'meeting') levels.push(level); });
  meeting = { native: true, off, timer: null };
  setMeetingUi(true);
  runMeetingClock(levels, elapsedMs);
}

async function stopMeeting() {
  if (!meeting) return;
  cancelAnimationFrame(meeting.timer);
  const current = meeting;
  meeting = null;
  const title = $('#meeting-title').value.trim() || `${t('reuniao.reuniao', {}, 'Reunião')} ${new Date().toLocaleString(locale(), { dateStyle: 'short', timeStyle: 'short' })}`;
  let id = null;
  if (current.native) {
    current.off();
    setMeetingUi(false);
    // O Rust fecha o WAV, mixa as trilhas e põe na fila (a reunião vira nota como o `meeting:done`).
    try {
      const stopped = await api.meetingStop({ title });
      id = stopped && stopped.id;
      if (stopped && stopped.warning) toast(t('js.meeting-partial', {}, 'A gravação foi interrompida por um erro; só parte da reunião foi guardada.'));
    } catch (err) { toast(errMsg(err)); }
  } else {
    const { wav, durationMs } = await current.rec.stop();
    setMeetingUi(false);
    id = await api.meetingDone(wav, { title, durationMs });
  }
  if (id) renderJob({ id, name: title, status: 'queued', progress: 0, segments: [] }, $('#meeting-jobs'));
  $('#meeting-clock').textContent = '00:00:00';
}
if (api.isTauri) {
  // A reunião terminou sozinha (limite de 4 h ou erro de captura): guarda o que foi gravado.
  api.on('meeting:ended', () => { if (meeting && meeting.native) stopMeeting(); });
  api.meetingStatus().then((s) => { if (s.active) resumeMeetingNative(s.elapsedMs); }).catch(() => {});
}
$('#meeting-btn').addEventListener('click', () => (meeting ? stopMeeting() : startMeeting()));

/* ---------- enviar ao Obsidian ---------- */
let obsTags = [];

function renderObsidianSent(relPath) {
  const b = $('#note-obsidian');
  b.classList.toggle('sent', !!relPath);
  b.title = relPath ? t('js.already-sent', { path: relPath }, 'Já enviada: {path}') : t('attr.enviar-ao-obsidian', {}, 'Enviar ao Obsidian');
}

function renderObsTags() {
  $('#obs-tags').replaceChildren(...obsTags.map((tag) => {
    const chip = el('span', 'chip', `#${tag}`);
    const x = el('button', null, '×');
    x.type = 'button';
    x.setAttribute('aria-label', t('js.remove-tag', { tag }, 'Remover {tag}'));
    x.onclick = () => { obsTags = obsTags.filter((t) => t !== tag); renderObsTags(); };
    chip.append(x);
    return chip;
  }));
}

function addObsTag(raw) {
  const tag = String(raw).trim().replace(/^#+/, '').replace(/\s+/g, '-').toLowerCase();
  if (tag && !obsTags.includes(tag)) { obsTags.push(tag); renderObsTags(); }
}

const fillDatalist = (sel, values) => $(sel).replaceChildren(...values.map((v) => new Option(v)));

async function openObsidian() {
  if (!settings.obsidianVault) {
    toast(t('js.pick-vault', {}, 'Escolha a pasta do Obsidian em Configurações'));
    showView('settings');
    return;
  }
  const btn = $('#note-obsidian');
  btn.disabled = true; btn.textContent = t('js.organizing', {}, 'Organizando…');
  try {
    const { folders, tags, presets, suggestion, aiError } = await api.obsidianSuggest(currentId);
    fillDatalist('#obs-folders', [...new Set([...presets, ...folders])]);
    fillDatalist('#obs-known-tags', tags);
    $('#obs-title').value = suggestion.title;
    $('#obs-folder').value = suggestion.folder;
    $('#obs-body').value = suggestion.body;
    obsTags = [];
    suggestion.tags.forEach(addObsTag);
    renderObsTags();
    $('#obs-status').textContent = aiError ? t('js.ai-unavailable-manual', { msg: aiError }, 'IA indisponível ({msg}). Preencha à mão.') : '';
    $('#obsidian').hidden = false;
    $('#obs-title').focus();
  } catch (err) {
    toast(errMsg(err));
  } finally {
    btn.disabled = false; btn.textContent = 'Obsidian';
  }
}

$('#note-obsidian').addEventListener('click', openObsidian);
$('#obs-cancel').addEventListener('click', () => ($('#obsidian').hidden = true));
$('#obs-tag-input').addEventListener('keydown', (e) => {
  if (e.key !== 'Enter' && e.key !== ',') return;
  e.preventDefault();
  addObsTag(e.target.value);
  e.target.value = '';
});
$('#obs-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  addObsTag($('#obs-tag-input').value);
  $('#obs-tag-input').value = '';
  const save = $('#obs-save');
  save.disabled = true;
  try {
    const { path } = await api.obsidianWrite(currentId, {
      title: $('#obs-title').value, folder: $('#obs-folder').value, tags: obsTags, body: $('#obs-body').value,
    });
    $('#obsidian').hidden = true;
    renderObsidianSent(path);
    toast(t('js.saved-in', { path }, 'Salvo em {path}'));
  } catch (err) {
    toast(t('js.save-failed', { msg: errMsg(err) }, 'Falha ao salvar: {msg}'));
  } finally {
    save.disabled = false;
  }
});

/* ---------- configurações ---------- */
function bindSettings() {
  $$('[data-setting]').forEach((el) => {
    const key = el.dataset.setting;
    if (el.classList.contains('seg')) {
      $$('button', el).forEach((b) => {
        b.setAttribute('aria-pressed', settings[key] === b.dataset.value);
        b.onclick = () => saveSetting(key, b.dataset.value);
      });
    } else if (el.type === 'checkbox') {
      el.checked = !!settings[key];
      el.onchange = () => saveSetting(key, el.checked);
    } else {
      el.value = settings[key] ?? '';
      el.onchange = () => saveSetting(key, el.value);
    }
  });
  const preset = $('#set-ai-preset');
  preset.value = [...preset.options].some((o) => o.value === settings.aiBaseUrl) ? settings.aiBaseUrl : '';
  $('#set-obsidian-vault').textContent = settings.obsidianVault || t('configuracoes.nenhuma-pasta-escolhida', {}, 'Nenhuma pasta escolhida');
  $('#set-obsidian-clear').hidden = !settings.obsidianVault;
  renderObsidianStatus();
}

async function renderObsidianStatus() {
  const warn = $('#set-obsidian-warn');
  if (!settings.obsidianVault) { warn.hidden = true; return; }
  const { exists, isVault } = await api.obsidianStatus();
  warn.textContent = exists ? t('configuracoes.esta-pasta-nao-e', {}, 'Esta pasta não é um vault do Obsidian. Os arquivos .md serão salvos normalmente.') : t('js.vault-missing', {}, 'Esta pasta não existe mais. Escolha outra.');
  warn.hidden = exists && isVault;
}

// Recarrega o dicionário e redesenha as partes que o JS escreve (listas, status, botões).
async function applyLanguage() {
  dict = await api.i18n();
  applyI18n();
  renderHotkey();
  bindSettings();
  renderList();
  if (currentId) openNote(currentId);
  renderEngine(await api.engineStatus());
  renderUpdate(updateState);
  setMeetingUi(!!meeting);
  renderPlugins();
  // Só refaz passos sem efeitos (o 2 reinstalaria o motor, o 3 pararia o teste de microfone).
  if (!$('#onboarding').hidden && [0, OB_LAST].includes(obStep)) goStep(obStep);
}

async function saveSetting(key, value) {
  settings = await api.setSettings({ [key]: value });
  bindSettings();
  applyTheme();
  renderHotkey();
  if (key === 'uiLanguage') await applyLanguage();
  if (key === 'restrictedMode') renderPlugins();
  if (['model', 'language', 'initialPrompt'].includes(key)) toast(t('js.engine-restart', {}, 'Motor será reiniciado'));
}

// Preenche todos os seletores de microfone (Configurações e onboarding).
// Antes da permissão de mic o Chromium não entrega os nomes; por isso roda de novo depois dela.
async function loadMics() {
  if (api.isTauri) return loadMicsNative();
  try {
    const devs = (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === 'audioinput' && d.deviceId && d.deviceId !== 'default' && d.deviceId !== 'communications');
    for (const sel of $$('select[data-setting="micDevice"]')) {
      sel.length = 1;
      devs.forEach((d, i) => sel.add(new Option(d.label || t('js.mic-n', { n: i + 1 }, 'Microfone {n}'), d.deviceId)));
      sel.value = settings.micDevice || 'default';
      if (sel.selectedIndex < 0) sel.value = 'default';
    }
  } catch {}
}
// Tauri: a lista vem do Rust (ids do endpoint do Windows). Um `micDevice` antigo do Chromium é migrado lá.
async function loadMicsNative() {
  try {
    const { devices, selected } = await api.listMics();
    for (const sel of $$('select[data-setting="micDevice"]')) {
      sel.length = 1;
      devices.forEach((d) => sel.add(new Option(d.name, d.id)));
      sel.value = selected || 'default';
      if (sel.selectedIndex < 0) sel.value = 'default';
    }
  } catch {}
}
navigator.mediaDevices?.addEventListener?.('devicechange', loadMics);

// Clicar de novo enquanto captura cancela. Antes, o segundo clique abria outra captura e a
// primeira, ao terminar vazia, restaurava o botão por cima da segunda (ficava "Alterar" capturando).
let capturingHotkey = false;
const swallowKey = (e) => { e.preventDefault(); e.stopPropagation(); };
$('#set-hotkey').addEventListener('click', async (e) => {
  const btn = e.currentTarget;
  if (capturingHotkey) return api.cancelHotkeyCapture();
  capturingHotkey = true;
  // Espaço/Enter num botão focado viram clique (e cancelariam a captura); tira o foco e
  // engole as teclas na janela enquanto captura. O hook global continua vendo tudo.
  btn.blur();
  window.addEventListener('keydown', swallowKey, true);
  window.addEventListener('keyup', swallowKey, true);
  btn.classList.add('capturing');
  $('#set-hotkey-label').textContent = '…';
  btn.lastChild.textContent = t('js.press-key', {}, 'Pressione até 3 teclas');
  let res = null;
  try { res = await api.captureHotkey(); } finally {
    capturingHotkey = false;
    window.removeEventListener('keydown', swallowKey, true);
    window.removeEventListener('keyup', swallowKey, true);
  }
  btn.classList.remove('capturing');
  btn.lastChild.textContent = t('configuracoes.alterar', {}, 'Alterar');
  // O main já salvou a combinação; aqui só atualiza a tela e avisa sobre teclas que digitam.
  if (res?.label && !res.error) settings = await api.getSettings();
  renderHotkey();
  if (res?.error === 'typing') toast(t('js.hotkey-typing-alone', { key: res.label }, '{key} sozinha digitaria no app. Combine com Ctrl, Alt ou Shift.'));
  else if (res?.typing) toast(t('js.hotkey-typing', {}, 'Atenção: as teclas do atalho também são digitadas no app em foco.'));
});
$$('[data-preview]').forEach((b) => b.addEventListener('click', () => api.previewOverlay(b.dataset.preview)));
$('#set-reinstall').addEventListener('click', () => openOnboarding(1));
$('#set-onboarding').addEventListener('click', () => openOnboarding(0));

/* ---------- atualizações do app ---------- */
let updateState = { state: 'idle' };
function renderUpdate(st) {
  updateState = st;
  const v = st.version ? ` ${st.version}` : '';
  const text = {
    unsupported: t('js.upd-unsupported', {}, 'Atualização automática só no app instalado'),
    idle: t('js.upd-idle', {}, 'Ainda não verificado'),
    checking: t('js.upd-checking', {}, 'Verificando…'),
    latest: t('js.upd-latest', {}, 'Você está na versão mais recente'),
    available: t('js.upd-available', { v }, 'Versão{v} disponível'),
    downloading: t('js.upd-downloading', { v, pct: st.percent || 0 }, 'Baixando{v}… {pct}%'),
    downloaded: t('js.upd-downloaded', { v }, 'Versão{v} pronta para instalar'),
    error: t('js.upd-error', { msg: st.error || t('js.upd-check-failed', {}, 'falha ao verificar') }, 'Erro: {msg}'),
  }[st.state];
  const action = { available: t('js.update', {}, 'Atualizar'), downloaded: t('js.restart-install', {}, 'Reiniciar e instalar') }[st.state] || t('configuracoes.verificar-agora', {}, 'Verificar agora');
  $('#update-status').textContent = text || '';
  $('#update-action').textContent = action;
  $('#update-action').disabled = ['unsupported', 'checking', 'downloading'].includes(st.state);
}
$('#update-action').addEventListener('click', () => {
  if (updateState.state === 'available') return api.downloadUpdate();
  if (updateState.state === 'downloaded') return api.installUpdate();
  return api.checkUpdates();
});
// Avisos do updater: nada de diálogo nativo; um banner discreto no rodapé.
function showUpdateNotice(n) {
  if (n.kind === 'latest') return toast(t('js.upd-latest', {}, 'Você está na versão mais recente'));
  if (n.kind === 'error') return toast(t('js.upd-notice-error', {}, 'Não foi possível verificar atualizações'));
  if (n.kind !== 'downloaded') return;
  $('#update-banner-text').textContent = t('js.upd-banner', { v: n.version ? ' ' + n.version : '' }, 'Versão{v} pronta. Instala em segundos, sem assistente.');
  $('#update-banner').hidden = false;
}
$('#update-banner-restart').addEventListener('click', () => api.installUpdate());
$('#update-banner-later').addEventListener('click', () => ($('#update-banner').hidden = true));
$('#set-ai-preset').addEventListener('change', (e) => { if (e.target.value) saveSetting('aiBaseUrl', e.target.value); });
$('#set-ai-models').addEventListener('click', async (e) => {
  const btn = e.currentTarget;
  btn.disabled = true;
  try {
    const models = await api.listModels();
    fillDatalist('#ai-models', models);
    toast(models.length ? t('js.models-found', { n: models.length }, '{n} modelos encontrados') : t('js.no-models', {}, 'Nenhum modelo encontrado'));
    $('[data-setting="aiModel"]').focus();
  } catch (err) {
    toast(t('js.ai-unavailable', { msg: errMsg(err) }, 'IA indisponível: {msg}'));
  } finally {
    btn.disabled = false;
  }
});
$('#set-obsidian-pick').addEventListener('click', async () => {
  try {
    if (await api.pickObsidianVault()) { settings = await api.getSettings(); bindSettings(); toast(t('js.vault-connected', {}, 'Pasta conectada')); }
  } catch (err) { toast(errMsg(err)); }
});
$('#set-obsidian-clear').addEventListener('click', () => saveSetting('obsidianVault', ''));

/* ---------- plugins ---------- */
// Erros do ipcMain chegam como "Error invoking remote method 'x': Error: msg".
const errMsg = (err) => String(err?.message || err).replace(/^Error invoking remote method '[^']*': (Error: )?/, '');

// Texto vindo de manifests e do catálogo é de terceiros: sempre textContent, nunca innerHTML.
function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
}

function pluginCard({ name, meta, description, error }) {
  const li = el('li', 'plugin card');
  const main = el('div', 'plugin-main');
  const head = el('div', 'plugin-head');
  head.append(el('strong', '', name), el('span', 'mono muted', meta));
  main.append(head);
  if (description) main.append(el('p', 'muted', description));
  if (error) main.append(el('p', 'plugin-error', error));
  const actions = el('div', 'plugin-actions');
  li.append(main, actions);
  return { li, main, actions };
}

function setPluginTab(tab) {
  $$('#plugins-tabs button').forEach((b) => b.setAttribute('aria-pressed', b.dataset.tab === tab));
  $$('[data-ptab]').forEach((p) => (p.hidden = p.dataset.ptab !== tab));
}
$$('#plugins-tabs button').forEach((b) => b.addEventListener('click', () => setPluginTab(b.dataset.tab)));

async function renderInstalled() {
  const list = await api.listPlugins();
  const ul = $('#plugins-installed');
  ul.replaceChildren();
  if (!list.length) {
    ul.append(el('li', 'list-empty', t('js.no-plugins', {}, 'Nenhum plugin instalado. Use a loja ou copie uma pasta para a pasta de plugins.')));
    return;
  }
  for (const p of list) {
    const m = p.manifest || {};
    let error = p.error;
    if (!error && p.enabled && !p.loaded && settings.restrictedMode) error = t('js.restricted', {}, 'Não carregado: modo restrito ligado.');
    const { li, main, actions } = pluginCard({
      name: m.name || p.id,
      meta: m.version ? `v${m.version} · ${m.author}` : p.id,
      description: m.description,
      error,
    });
    if (p.commands.length) {
      const cmds = el('div', 'row-tight');
      for (const c of p.commands) {
        const b = el('button', 'btn btn-sm', c.name);
        b.addEventListener('click', () => api.runPluginCommand(p.id, c.id).catch((err) => toast(errMsg(err))));
        cmds.append(b);
      }
      main.append(cmds);
    }
    const toggle = el('span', 'toggle');
    const input = el('input');
    input.type = 'checkbox';
    input.checked = p.enabled;
    // No Tauri, plugin da API antiga (needsUpdate) aparece com o aviso, mas não pode ser ativado.
    input.disabled = !p.manifest || (api.isTauri && !!p.needsUpdate);
    input.setAttribute('aria-label', t('js.enable-plugin', { name: m.name || p.id }, 'Ativar {name}'));
    input.addEventListener('change', () => (input.checked ? api.enablePlugin(p.id) : api.disablePlugin(p.id)));
    toggle.append(input, el('span'));
    const remove = el('button', 'btn btn-sm btn-ghost btn-danger', t('js.uninstall', {}, 'Desinstalar'));
    remove.addEventListener('click', async () => {
      if (!confirm(t('js.uninstall-confirm', { name: m.name || p.id }, 'Desinstalar {name}? A pasta do plugin será apagada.'))) return;
      await api.uninstallPlugin(p.id);
      renderStore();
    });
    actions.append(remove, toggle);
    ul.append(li);
  }
}

let catalog = null; // { plugins, offline }

async function loadCatalog() {
  $('#store-status').textContent = t('js.loading-catalog', {}, 'Carregando catálogo…');
  try {
    catalog = await api.storeCatalog();
    const sel = $('#store-category');
    const cats = [...new Set(catalog.plugins.map((p) => p.category).filter(Boolean))].sort();
    sel.replaceChildren(new Option(t('plugins.todas-as-categorias', {}, 'Todas as categorias'), ''), ...cats.map((c) => new Option(c, c)));
  } catch (err) {
    catalog = { plugins: [], offline: true };
  }
  renderStore();
}

async function renderStore() {
  if (!catalog) return;
  const installed = new Set((await api.listPlugins()).map((p) => p.id));
  const q = $('#store-search').value.trim().toLowerCase();
  const cat = $('#store-category').value;
  const items = catalog.plugins.filter((p) =>
    (!cat || p.category === cat) &&
    (!q || p.name.toLowerCase().includes(q) || p.description.toLowerCase().includes(q) || p.author.toLowerCase().includes(q)));
  $('#store-status').textContent = catalog.offline ? t('js.catalog-offline', {}, 'Sem conexão: mostrando o último catálogo salvo.') : catalog.unavailable ? t('js.catalog-unavailable', {}, 'Catálogo indisponível no momento.') : '';
  const ul = $('#store-list');
  ul.replaceChildren();
  if (!items.length) {
    ul.append(el('li', 'list-empty', catalog.plugins.length ? t('js.nothing-found', {}, 'Nada encontrado.') : t('js.catalog-empty', {}, 'Catálogo vazio ou indisponível.')));
    return;
  }
  for (const p of items) {
    const { li, main, actions } = pluginCard({ name: p.name, meta: [p.author, p.category].filter(Boolean).join(' · '), description: p.description });
    if (p.permissions.length) main.append(el('p', 'mono muted', t('js.permissions', { list: p.permissions.join(', ') }, 'Permissões: {list}')));
    const repo = el('button', 'btn btn-sm btn-ghost', t('js.repository', {}, 'Repositório ↗'));
    repo.addEventListener('click', () => api.openExternal(`https://github.com/${p.repo}`));
    const install = el('button', `btn btn-sm ${installed.has(p.id) ? '' : 'btn-primary'}`, installed.has(p.id) ? t('js.installed', {}, 'Instalado') : t('js.install', {}, 'Instalar'));
    install.disabled = installed.has(p.id);
    install.addEventListener('click', () => installFromStore(p, install));
    actions.append(repo, install);
    ul.append(li);
  }
}

async function installFromStore(p, btn) {
  const perms = p.permissions.length ? p.permissions.join(', ') : t('js.no-perms', {}, 'nenhuma declarada');
  if (!confirm(t('js.install-confirm', { name: p.name, repo: p.repo, perms }, 'Instalar "{name}" de {repo}?\n\nPermissões: {perms}\n\nPlugins rodam com o mesmo acesso do aplicativo. Só instale se confiar no autor.'))) return;
  btn.disabled = true; btn.textContent = t('js.installing', {}, 'Instalando…');
  try {
    await api.installPlugin(p.id);
    toast(t('js.installed-toast', { name: p.name }, '{name} instalado. Ative na aba Instalados.'));
  } catch (err) {
    toast(t('js.install-failed', { msg: errMsg(err) }, 'Falha ao instalar: {msg}'));
  }
  renderStore();
}

$('#store-search').addEventListener('input', renderStore);
$('#store-category').addEventListener('change', renderStore);

async function checkUpdates() {
  const btn = $('#updates-check');
  btn.disabled = true; btn.textContent = t('js.searching', {}, 'Procurando…');
  const ul = $('#updates-list');
  try {
    const ups = await api.checkPluginUpdates();
    $('#updates-count').textContent = ups.length || '';
    ul.replaceChildren();
    if (!ups.length) ul.append(el('li', 'list-empty', t('js.all-updated', {}, 'Tudo atualizado.')));
    for (const u of ups) {
      const { li, actions } = pluginCard({
        name: u.name, meta: `v${u.current} → v${u.latest}`,
        error: u.compatible ? null : t('js.requires', { v: u.minAppVersion }, 'Requer SpeakToAll {v} ou mais novo.'),
      });
      const b = el('button', 'btn btn-sm btn-primary', t('js.update', {}, 'Atualizar'));
      b.disabled = !u.compatible;
      b.addEventListener('click', async () => {
        b.disabled = true; b.textContent = t('js.updating', {}, 'Atualizando…');
        try { await api.updatePlugin(u.id); toast(t('js.updated', { name: u.name }, '{name} atualizado')); checkUpdates(); } catch (err) { toast(t('js.failed', { msg: errMsg(err) }, 'Falha: {msg}')); b.disabled = false; b.textContent = t('js.update', {}, 'Atualizar'); }
      });
      actions.append(b);
      ul.append(li);
    }
  } catch (err) {
    toast(t('js.search-failed', { msg: errMsg(err) }, 'Não foi possível procurar: {msg}'));
  } finally {
    btn.disabled = false; btn.textContent = t('plugins.procurar-atualizacoes', {}, 'Procurar atualizações');
  }
}
$('#updates-check').addEventListener('click', checkUpdates);

// Catálogo só é baixado quando a aba Loja é aberta (o app funciona offline por padrão).
$$('#plugins-tabs button').forEach((b) => b.addEventListener('click', () => { if (b.dataset.tab === 'store' && !catalog) loadCatalog(); }));

function renderPlugins() { renderInstalled(); renderStore(); }

$('#plugins-folder').addEventListener('click', () => api.openPluginsFolder());
$('#plugins-reload').addEventListener('click', async () => { await api.reloadPlugins(); toast(t('js.plugins-reloaded', {}, 'Plugins recarregados')); });

/* ---------- onboarding ---------- */
const OB_LAST = 4;
let obStep = 0;
// A detecção do hardware pode levar segundos: a recomendação só vale se a pessoa ainda não escolheu.
let obModel = null;
let obModelTouched = false;
let obHw = null;
let obMic = null;

function openOnboarding(step = 0) { $('#onboarding').hidden = false; goStep(step); }

function goStep(n) {
  obStep = n;
  $$('.ob-step').forEach((s) => (s.hidden = +s.dataset.step !== n));
  $('#ob-steps').innerHTML = Array.from({ length: OB_LAST + 1 }, (_, i) => `<i class="${i <= n ? 'on' : ''}"></i>`).join('');
  $('#ob-back').style.visibility = n > 0 && n !== 2 ? 'visible' : 'hidden';
  $('#ob-next').textContent = n === 0 ? t('onboarding.comecar', {}, 'Começar') : n === OB_LAST ? t('js.finish', {}, 'Concluir') : n === 1 ? t('js.download', {}, 'Baixar') : t('js.continue', {}, 'Continuar');
  $('#ob-next').disabled = false;
  if (n === 1) { $('#ob-next').disabled = !obHw && !obModelTouched; detectHw(); }
  if (n === 2) runInstall();
  if (n !== 3) stopMicTest();
}

function paintModel() {
  $$('#ob-model-choice button').forEach((b) => b.setAttribute('aria-pressed', b.dataset.value === obModel));
}

async function detectHw() {
  const hw = obHw || (obHw = await api.detectHardware());
  $('#ob-hw').innerHTML = '';
  for (const [k, v] of [['CPU', hw.cpu], [t('js.memory', {}, 'Memória'), `${hw.ramGb} GB`], ['GPU', hw.gpu || t('js.no-nvidia', {}, 'nenhuma NVIDIA')]]) {
    const dt = document.createElement('dt'); dt.textContent = k;
    const dd = document.createElement('dd'); dd.textContent = v;
    $('#ob-hw').append(dt, dd);
  }
  if (!obModelTouched) obModel = hw.recommendedModel;
  $$('#ob-model-choice button').forEach((b) => {
    $('.rec', b)?.remove();
    if (b.dataset.value === hw.recommendedModel) b.insertAdjacentHTML('beforeend', `<span class="rec">${t('js.recommended', {}, 'RECOMENDADO')}</span>`);
  });
  paintModel();
  if (obStep === 1) $('#ob-next').disabled = false;
}
$$('#ob-model-choice button').forEach((b) => b.addEventListener('click', () => {
  obModel = b.dataset.value;
  obModelTouched = true;
  paintModel();
  if (obStep === 1) $('#ob-next').disabled = false;
}));

async function runInstall() {
  const model = obModel || settings.model;
  $('#ob-next').disabled = true;
  $('#ob-model').textContent = model;
  ['engine', 'model'].forEach((s) => { $(`#ob-p-${s}`).style.width = '0'; $(`#ob-t-${s}`).textContent = '0%'; });
  const off = api.on('engine:progress', ({ stage, percent, totalMb }) => {
    if (stage === 'starting') { $('#ob-dl-status').textContent = t('js.loading-model', {}, 'Carregando modelo na memória…'); return; }
    $(`#ob-p-${stage}`).style.width = `${percent}%`;
    $(`#ob-t-${stage}`).textContent = `${percent}%`;
    $('#ob-dl-status').textContent = `${stage === 'engine' ? 'faster-whisper' : model} · ${Math.round((totalMb * percent) / 100)} / ${totalMb} MB`;
  });
  // O main grava o modelo só quando a instalação termina (gravar antes reiniciava o motor no meio).
  try {
    await api.installEngine({ model });
    settings = await api.getSettings();
    bindSettings();
    $('#ob-dl-status').textContent = t('onboarding.pronto', {}, 'Pronto.');
    $('#ob-next').disabled = false;
  } catch (err) {
    $('#ob-dl-status').textContent = t('js.upd-error', { msg: errMsg(err) }, 'Erro: {msg}');
    $('#ob-back').style.visibility = 'visible';
  } finally {
    off();
  }
}

async function startMicTest() {
  const levels = [];
  let rec;
  if (api.isTauri) {
    // Tauri: o Rust abre o microfone e manda os níveis; o dispositivo é o do seletor (já salvo ou ainda não).
    const off = api.on('audio:level', ({ source, level }) => { if (source === 'test') levels.push(level); });
    try {
      const started = await api.micTestStart($('#ob-mic-select').value || 'default');
      if (started.fellBack) toast(t('js.mic-fallback', {}, 'Microfone escolhido não encontrado. Usando o padrão do sistema.'));
    } catch (err) { off(); throw err; }
    rec = { stop: () => { off(); api.micTestStop().catch(() => {}); } };
  } else {
    const { stream, fellBack } = await openMic(settings.micDevice);
    if (fellBack) toast(t('js.mic-fallback', {}, 'Microfone escolhido não encontrado. Usando o padrão do sistema.'));
    rec = await createRecorder([stream], (lv) => levels.push(lv));
  }
  const loop = () => { drawBars($('#ob-mic'), levels, getComputedStyle(document.body).getPropertyValue('--sta-cobalt')); obMic.raf = requestAnimationFrame(loop); };
  obMic = { rec, raf: 0 };
  loop();
  loadMics();
}
function stopMicTest() {
  if (!obMic) return;
  cancelAnimationFrame(obMic.raf);
  obMic.rec.stop();
  obMic = null;
}
$('#ob-mic-btn').addEventListener('click', async () => {
  try { await startMicTest(); $('#ob-mic-btn').hidden = true; } catch { toast(t('js.mic-denied', {}, 'Permissão de microfone negada')); }
});

// Trocar o mic no onboarding reinicia o teste com o dispositivo novo (o onchange salva a escolha).
$('#ob-mic-select').addEventListener('change', async () => {
  if (!obMic) return;
  stopMicTest();
  await new Promise((r) => setTimeout(r, 50));
  try { await startMicTest(); } catch { toast(t('overlay.mic-unavailable', {}, 'Microfone indisponível')); }
});

$('#ob-back').addEventListener('click', () => goStep(Math.max(0, obStep - (obStep === 3 ? 2 : 1))));
$('#ob-next').addEventListener('click', async () => {
  if (obStep < OB_LAST) return goStep(obStep + 1);
  await saveSetting('onboarded', true);
  $('#onboarding').hidden = true;
});

/* ---------- menu do botão direito ---------- */
// Substitui o menu nativo: em campos, Desfazer/Recortar/Copiar/Colar/Selecionar tudo; com texto
// selecionado no conteúdo, Copiar; no resto da interface, nada.
let ctxMenu = null;
function closeCtxMenu() { ctxMenu?.remove(); ctxMenu = null; }
function openCtxMenu(x, y, items) {
  closeCtxMenu();
  const m = document.createElement('div');
  m.className = 'ctx-menu';
  m.setAttribute('role', 'menu');
  for (const it of items) {
    if (it === '-') { m.append(document.createElement('hr')); continue; }
    const b = document.createElement('button');
    b.setAttribute('role', 'menuitem');
    b.disabled = !!it.disabled;
    b.innerHTML = `<span></span><kbd>${it.keys || ''}</kbd>`;
    b.firstChild.textContent = it.label;
    b.addEventListener('click', () => { closeCtxMenu(); it.run(); });
    m.append(b);
  }
  document.body.append(m);
  const r = m.getBoundingClientRect();
  m.style.left = `${Math.max(4, Math.min(x, innerWidth - r.width - 4))}px`;
  m.style.top = `${Math.max(4, Math.min(y, innerHeight - r.height - 4))}px`;
  ctxMenu = m;
}
document.addEventListener('contextmenu', (e) => {
  e.preventDefault();
  const field = e.target.closest('input:not([type=checkbox]):not([type=radio]):not([type=range]), textarea, [contenteditable]');
  const sel = String(window.getSelection() || '');
  const hasSel = field ? field.selectionStart !== field.selectionEnd || !!sel : !!sel;
  const cmd = (c) => () => { field?.focus(); api.editCommand(c); };
  let items;
  if (field) {
    const ro = field.readOnly || field.disabled;
    items = [
      { label: t('menu.desfazer', {}, 'Desfazer'), keys: 'Ctrl+Z', disabled: ro, run: cmd('undo') }, '-',
      { label: t('menu.recortar', {}, 'Recortar'), keys: 'Ctrl+X', disabled: ro || !hasSel, run: cmd('cut') },
      { label: t('menu.copiar', {}, 'Copiar'), keys: 'Ctrl+C', disabled: !hasSel, run: cmd('copy') },
      { label: t('menu.colar', {}, 'Colar'), keys: 'Ctrl+V', disabled: ro, run: cmd('paste') }, '-',
      { label: t('menu.selecionar-tudo', {}, 'Selecionar tudo'), keys: 'Ctrl+A', run: cmd('selectAll') },
    ];
  } else if (sel && e.target.closest('.selectable')) {
    items = [{ label: t('menu.copiar', {}, 'Copiar'), keys: 'Ctrl+C', run: cmd('copy') }];
  } else return closeCtxMenu();
  openCtxMenu(e.clientX, e.clientY, items);
});
document.addEventListener('mousedown', (e) => { if (ctxMenu && !ctxMenu.contains(e.target)) closeCtxMenu(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeCtxMenu(); });
window.addEventListener('blur', closeCtxMenu);
window.addEventListener('resize', closeCtxMenu);

/* ---------- inicialização ---------- */
(async function init() {
  [settings, dict] = await Promise.all([api.getSettings(), api.i18n()]);
  applyI18n();
  // Depois de carregar `settings`: o Esc precisa saber o `windowMode` salvo.
  if (api.isTauri) setupTauriWindow();
  applyTheme();
  renderHotkey();
  bindSettings();
  loadMics();
  renderEngine(await api.engineStatus());
  api.on('engine:status', renderEngine);
  // Quem atualizou de uma versão com o whisper.cpp não tem o motor novo: leva direto para a escolha do modelo.
  const st0 = await api.engineStatus();
  if (settings.onboarded && !st0.installed) {
    obModel = settings.model;
    $('#ob-upgrade-note').hidden = false;
    openOnboarding(1);
  }
  api.on('settings:changed', (s) => {
    const themeChanged = settings.theme !== s.theme;
    settings = s;
    // No Tauri o Rust também aplica a janela; aqui repintamos o CSS. Só quando o tema mudou
    // (o saveSetting já chama applyTheme, mas pode haver mudança vinda da bandeja).
    if (api.isTauri && themeChanged) applyTheme();
  });
  api.on('plugins:changed', renderPlugins);
  api.on('plugins:notice', ({ name, message }) => toast(`${name}: ${message}`));
  renderPlugins();
  renderUpdate(await api.updateStatus());
  api.on('update:status', renderUpdate);
  api.on('update:notice', showUpdateNotice);
  api.on('window:fullscreen', (on) => document.body.classList.toggle('fullscreen', on));
  api.on('notes:changed', loadNotes);
  api.on('dictation:state', ({ state }) => { if (state === 'needs-setup') openOnboarding(0); });
  await loadNotes();

  // Sempre abre na aba principal; ao voltar do segundo plano também.
  showView('notes', { animate: false });
  api.on('window:shown', () => showView('notes'));
  lobby.finish();
  if (notes[0]) openNote(notes[0].id);

  const st = await api.engineStatus();
  if (!settings.onboarded || !st.installed) openOnboarding(0);
})();

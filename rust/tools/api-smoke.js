'use strict';
// Проверка Rust-бэкенда: гоняем те же запросы, что делает интерфейс.
const base = process.argv[2] || 'http://127.0.0.1:12161';
let passed = 0;
let failed = 0;

function check(name, ok, extra = '') {
  if (ok) {
    passed += 1;
    console.log(`  OK   ${name}${extra ? ' — ' + extra : ''}`);
  } else {
    failed += 1;
    console.log(`  FAIL ${name}${extra ? ' — ' + extra : ''}`);
  }
}

async function api(path, options = {}) {
  const res = await fetch(base + path, {
    method: options.method || 'GET',
    headers: options.body ? { 'content-type': 'application/json' } : undefined,
    body: options.body ? JSON.stringify(options.body) : undefined,
  });
  const text = await res.text();
  let data;
  try {
    data = JSON.parse(text);
  } catch {
    data = text;
  }
  return { status: res.status, data };
}

(async () => {
  console.log('== базовые ==');
  const health = await api('/api/health');
  check('GET /api/health', health.status === 200 && health.data.ok === true, `engine=${health.data.engine}`);
  check('python найден', health.data.python === true);
  check('ffmpeg найден', health.data.ffmpeg === true);

  const settings = await api('/api/settings');
  check('GET /api/settings', settings.status === 200 && Boolean(settings.data.settings), settings.data.settings?.quality);
  check('секреты не утекают', settings.data.settings && settings.data.settings.oauthToken === undefined);

  const put = await api('/api/settings', { method: 'PUT', body: { quality: '256' } });
  check('PUT /api/settings', put.status === 200 && put.data.settings.quality === '256');
  await api('/api/settings', { method: 'PUT', body: { quality: settings.data.settings.quality } });

  console.log('== статика ==');
  const index = await fetch(base + '/');
  const html = await index.text();
  check('GET /', index.status === 200 && html.includes('SoundCloud Downloader'));
  const css = await fetch(base + '/styles.css');
  check('GET /styles.css', css.status === 200 && (await css.text()).length > 1000);
  const nope = await fetch(base + '/../server.js');
  check('обход каталога запрещён', nope.status === 404 || nope.status === 403, `status=${nope.status}`);
  const api404 = await api('/api/unknown');
  check('неизвестный API = 404', api404.status === 404);

  console.log('== аккаунты ==');
  const auth = await api('/api/auth/status');
  check('GET /api/auth/status', auth.status === 200 && typeof auth.data.connected === 'boolean', `connected=${auth.data.connected}`);
  const browsers = await api('/api/auth/browsers');
  check('GET /api/auth/browsers', browsers.status === 200 && Array.isArray(browsers.data.browsers), (browsers.data.browsers || []).map((b) => b.id).join(','));
  const sp = await api('/api/spotify/status');
  check('GET /api/spotify/status', sp.status === 200 && typeof sp.data.connected === 'boolean');

  console.log('== загрузки (состояние) ==');
  const state = await api('/api/downloads');
  check('GET /api/downloads', state.status === 200 && Array.isArray(state.data.jobs) && Array.isArray(state.data.history), `jobs=${state.data.jobs?.length} history=${state.data.history?.length}`);

  console.log('== открыть папку ==');
  const openAll = await api('/api/open-folder', { method: 'POST', body: {} });
  check('POST /api/open-folder (папка загрузок)', openAll.status === 200 && openAll.data.ok === true, `${openAll.data.method || openAll.data.error}`);
  const outside = await api('/api/open-folder', { method: 'POST', body: { path: 'C:\\Windows' } });
  check('посторонний путь отклонён', outside.status === 400, outside.data.error);
  if (state.data.history.length) {
    const first = state.data.history[0];
    const openOld = await api('/api/open-folder', { method: 'POST', body: { path: first.dir, file: first.file } });
    check('POST /api/open-folder (старый трек из истории)', openOld.status === 200 && openOld.data.ok === true, `${openOld.data.method || openOld.data.error}`);
  }

  console.log('== поиск SoundCloud ==');
  const search = await api('/api/search?q=' + encodeURIComponent('rick astley'));
  check('GET /api/search', search.status === 200 && Array.isArray(search.data.entries), `entries=${search.data.entries?.length}`);
  if (search.data.entries && search.data.entries.length) {
    const track = search.data.entries.find((e) => e.type === 'track') || search.data.entries[0];
    check('трек содержит поля интерфейса', Boolean(track.title && track.url && track.artist), `${track.artist} — ${track.title}`);

    console.log('== resolve ==');
    const resolved = await api('/api/resolve', { method: 'POST', body: { url: track.url } });
    check('POST /api/resolve (трек)', resolved.status === 200 && resolved.data.type === 'track', resolved.data.title || resolved.data.error);
  }

  console.log('== SSE ==');
  const eventsOk = await new Promise((resolve) => {
    const controller = new AbortController();
    const timer = setTimeout(() => {
      controller.abort();
      resolve(false);
    }, 5000);
    fetch(base + '/api/events', { signal: controller.signal })
      .then(async (res) => {
        const reader = res.body.getReader();
        const { value } = await reader.read();
        const text = new TextDecoder().decode(value || new Uint8Array());
        clearTimeout(timer);
        controller.abort();
        resolve(res.status === 200 && text.includes('event: state'));
      })
      .catch(() => {
        clearTimeout(timer);
        resolve(false);
      });
  });
  check('GET /api/events (SSE)', eventsOk);

  console.log(`\nИтог: ${passed} ок, ${failed} с ошибками`);
  process.exit(failed ? 1 : 0);
})();

'use strict';

(() => {
  /* ------------------------------ утилиты ------------------------------ */

  const $ = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));

  const esc = (value) =>
    String(value == null ? '' : value).replace(
      /[&<>"']/g,
      (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]
    );

  function plural(n, forms) {
    const num = Math.abs(n) % 100;
    const last = num % 10;
    if (num > 10 && num < 20) return forms[2];
    if (last > 1 && last < 5) return forms[1];
    if (last === 1) return forms[0];
    return forms[2];
  }

  function fmtDuration(ms) {
    const total = Math.round((Number(ms) || 0) / 1000);
    if (!total) return '—';
    const h = Math.floor(total / 3600);
    const m = Math.floor((total % 3600) / 60);
    const s = total % 60;
    if (h) return `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
    return `${m}:${String(s).padStart(2, '0')}`;
  }

  function fmtTotal(ms) {
    const total = Math.round((Number(ms) || 0) / 1000);
    const h = Math.floor(total / 3600);
    const m = Math.round((total % 3600) / 60);
    if (h) return `${h} ч ${m} мин`;
    return `${m} мин`;
  }

  function fmtBytes(bytes) {
    const n = Number(bytes) || 0;
    if (n > 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} МБ`;
    if (n > 1024) return `${Math.round(n / 1024)} КБ`;
    return `${n} Б`;
  }

  function fmtDate(ms) {
    const n = Number(ms) || 0;
    if (!n) return '';
    try {
      return new Date(n).toLocaleString('ru-RU', {
        day: '2-digit',
        month: '2-digit',
        year: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
      });
    } catch {
      return '';
    }
  }

  const SOURCE_LABELS = {
    soundcloud: 'SoundCloud',
    youtube: 'YouTube',
    spotify: 'Spotify',
  };

  const STATUS_LABELS = {
    queued: 'В очереди',
    downloading: 'Загружается',
    processing: 'Обработка',
    done: 'Готово',
    skipped: 'Уже скачан',
    error: 'Ошибка',
    canceled: 'Отменено',
  };

  const RESOURCE_LABELS = {
    tracks: 'Треки',
    likes: 'Лайки',
    playlists: 'Плейлисты',
    reposts: 'Репосты',
    albums: 'Альбомы',
  };

  const ICON = {
    download:
      '<svg class="icon" viewBox="0 0 24 24"><use href="#i-download"/></svg>',
    folder: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-folder"/></svg>',
    close: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-close"/></svg>',
    retry: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-retry"/></svg>',
    trash: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-trash"/></svg>',
    heart: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-heart"/></svg>',
    playlist: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-playlist"/></svg>',
    chevron: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-chevron"/></svg>',
    spark: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-spark"/></svg>',
    external: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-external"/></svg>',
    user: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-user"/></svg>',
    link: '<svg class="icon" viewBox="0 0 24 24"><use href="#i-link"/></svg>',
  };

  const state = {
    auth: { connected: false, user: null },
    spotify: { connected: false, user: null },
    settings: null,
    browsers: [],
    view: null,
    selected: new Set(),
    downloads: [],
    history: [],
    loading: false,
    loadingMore: false,
    error: null,
    lastAction: null,
    downloadsSignature: '',
    drawerOpen: false,
    settingsQuality: '320',
    source: 'soundcloud',
    youtubeProfileUrl: null,
    spotifyProfileUrl: null,
    spotifyPending: null,
    pendingYoutubeProfile: false,
    historyItems: [],
    historyLoading: false,
    components: null,
    updateInfo: null,
    updateBusy: false,
  };

  /** Переключение вкладки источника поиска. */
  function setSourceTab(source, clearView = true) {
    if (!['soundcloud', 'youtube', 'spotify'].includes(source)) return;
    const changed = state.source !== source;
    state.source = source;
    for (const tab of document.querySelectorAll('.source-tab')) {
      tab.classList.toggle('active', tab.dataset.source === source);
    }
    document.body.dataset.source = source;
    const input = $('#search-input');
    if (input) {
      input.placeholder =
        source === 'youtube'
          ? 'Вставьте ссылку YouTube или найдите видео по названию'
          : source === 'spotify'
            ? 'Вставьте ссылку Spotify: трек, альбом или плейлист'
            : 'Вставьте ссылку SoundCloud — или найдите музыку по названию';
    }
    if (clearView && changed) {
      state.view = null;
      state.error = null;
      state.selected.clear();
      renderContent();
    }
    renderQuick();
  }

  /* -------------------------------- API -------------------------------- */

  async function api(path, { method = 'GET', body } = {}) {
    let res;
    try {
      res = await fetch(path, {
        method,
        headers: body ? { 'content-type': 'application/json' } : undefined,
        body: body ? JSON.stringify(body) : undefined,
      });
    } catch {
      throw new Error('Нет связи с приложением. Перезапустите его.');
    }
    let data = {};
    try {
      data = await res.json();
    } catch {
      data = {};
    }
    if (!res.ok) {
      const err = new Error(data.error || `Ошибка ${res.status}`);
      err.status = res.status;
      throw err;
    }
    return data;
  }

  /* ------------------------------- тосты ------------------------------- */

  function toast(message, type = 'info', timeout = 4200) {
    const el = document.createElement('div');
    el.className = `toast ${type}`;
    el.textContent = message;
    $('#toasts').appendChild(el);
    setTimeout(() => {
      el.classList.add('leaving');
      setTimeout(() => el.remove(), 200);
    }, timeout);
  }

  /* ------------------------------- модалки ----------------------------- */

  function openModal(id) {
    const el = document.getElementById(id);
    if (!el) return;
    el.hidden = false;
    document.body.classList.add('no-scroll');
    requestAnimationFrame(() => el.classList.add('visible'));
  }

  function closeModal(id) {
    const el = document.getElementById(id);
    if (!el) return;
    el.classList.remove('visible');
    document.body.classList.remove('no-scroll');
    setTimeout(() => {
      el.hidden = true;
    }, 200);
  }

  /* ------------------------------ аккаунт ------------------------------ */

  function renderAuth() {
    const slot = $('#auth-slot');
    const { connected, user } = state.auth;
    if (connected && user) {
      slot.innerHTML = `
        <button class="account-chip" id="btn-account" title="Аккаунт SoundCloud">
          ${
            user.avatar
              ? `<img class="avatar" src="${esc(user.avatar)}" alt="" loading="lazy" onerror="this.style.display='none'"/>`
              : '<span class="avatar avatar-fallback"></span>'
          }
          <span class="hide-sm">${esc(user.username)}</span>
          <svg class="icon chip-caret" viewBox="0 0 24 24"><path d="m6 9 6 6 6-6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>
        </button>
        <div class="auth-menu" id="auth-menu" hidden>
          <div class="auth-menu-head">
            <b>${esc(user.username)}</b>
            <span>${user.followers ? esc(user.followers.toLocaleString('ru-RU')) + ' подписчиков' : 'SoundCloud'}</span>
          </div>
          <button class="menu-item" id="btn-logout">${ICON.user} Отключить аккаунт</button>
        </div>`;
    } else {
      slot.innerHTML = `<button class="btn btn-primary" id="btn-connect">Подключить SoundCloud</button>`;
    }
  }

  function quickAvatar(user) {
    if (user && user.avatar) {
      return `<img class="avatar" src="${esc(user.avatar)}" alt="" loading="lazy" onerror="this.style.display='none'"/>`;
    }
    return '<span class="avatar avatar-fallback"></span>';
  }

  function renderQuick() {
    const row = $('#quick-row');
    if (!row) return;
    const chips = [];

    if (state.source === 'soundcloud') {
      if (state.auth.connected) {
        chips.push(`<button class="quick-chip" data-quick="likes">${ICON.heart} Мои лайки</button>`);
        chips.push(`<button class="quick-chip" data-quick="playlists">${ICON.playlist} Мои плейлисты</button>`);
        chips.push(`<button class="quick-chip" data-quick="profile">${ICON.user} Мой профиль</button>`);
      } else {
        chips.push(
          `<button class="quick-chip quick-chip-accent" data-quick="connect-sc">${ICON.user} Подключить SoundCloud</button>`
        );
      }
    } else if (state.source === 'youtube') {
      chips.push(`<button class="quick-chip" data-quick="yt-paste">${ICON.link} Вставьте ссылку</button>`);
      chips.push(
        `<button class="quick-chip" data-quick="yt-profile">${ICON.user} Мой профиль на YouTube</button>`
      );
      chips.push(`<button class="quick-chip" data-quick="yt-playlists">${ICON.playlist} Мои плейлисты</button>`);
    } else if (state.source === 'spotify') {
      chips.push(`<button class="quick-chip" data-quick="sp-likes">${ICON.heart} Мои лайки</button>`);
      chips.push(`<button class="quick-chip" data-quick="sp-paste">${ICON.link} Вставьте ссылку</button>`);
      chips.push(`<button class="quick-chip" data-quick="sp-profile">${ICON.user} Мой профиль</button>`);
      chips.push(`<button class="quick-chip" data-quick="sp-playlists">${ICON.playlist} Мои плейлисты</button>`);
      if (state.spotify.connected && state.spotify.user) {
        chips.push(
          `<button class="quick-chip quick-chip-account" data-quick="sp-account" title="Аккаунт Spotify">
             ${quickAvatar(state.spotify.user)}<span class="hide-sm">${esc(state.spotify.user.username)}</span>
           </button>`
        );
      }
    }

    row.innerHTML = chips.join('');
  }

  /** Открывает нужную вкладку и ставит курсор в поиск — останется только вставить ссылку. */
  function focusPaste(source) {
    setSourceTab(source, false);
    const input = $('#search-input');
    if (!input) return;
    input.value = '';
    input.focus();
    input.select();
    if (source === 'youtube') {
      toast('Вставьте ссылку на свой канал, видео или плейлист YouTube.', 'info', 5000);
    } else if (source === 'spotify') {
      toast('Вставьте ссылку Spotify: трек, альбом, плейлист или профиль.', 'info', 5000);
    }
  }

  /** Приводит ссылку канала YouTube к базовому виду без /videos и /playlists. */
  function youtubeBaseUrl(value) {
    try {
      const url = new URL(value);
      if (!/(^|\.)youtube\.com$/i.test(url.hostname)) return null;
      const path = url.pathname.replace(/\/(videos|playlists|streams|shorts)\/?$/i, '').replace(/\/+$/, '');
      if (!path) return null;
      return `https://www.youtube.com${path}`;
    } catch {
      return null;
    }
  }

  function openYouTubeProfile(tab) {
    setSourceTab('youtube', false);
    const base = youtubeBaseUrl(state.youtubeProfileUrl);
    if (!base) {
      state.pendingYoutubeProfile = true;
      focusPaste('youtube');
      toast('Вставьте ссылку на свой канал YouTube один раз — приложение её запомнит.', 'info', 6500);
      return;
    }
    openInput(`${base}/${tab === 'playlists' ? 'playlists' : 'videos'}`);
  }

  /* ------------------------------- рендер ------------------------------ */

  function setLoading(value) {
    state.loading = value;
    renderContent();
  }

  function renderContent() {
    const root = $('#content');
    if (state.loading) {
      root.innerHTML = skeletonView();
      return;
    }
    if (state.error) {
      root.innerHTML = errorView(state.error);
      return;
    }
    if (!state.view) {
      root.innerHTML = homeView();
      return;
    }
    root.innerHTML = listView(state.view);
    syncSelectAll();
    updateSelectionBar();
  }

  function skeletonView() {
    const rows = Array.from({ length: 7 })
      .map(
        () => `
        <div class="sk-row">
          <div class="sk sk-art"></div>
          <div class="sk-lines">
            <div class="sk sk-line" style="width:${52 + Math.random() * 30}%"></div>
            <div class="sk sk-line short"></div>
          </div>
        </div>`
      )
      .join('');
    return `<div class="view"><div class="skeleton-list">${rows}</div></div>`;
  }

  function errorView(message) {
    return `
      <div class="view">
        <div class="state-card">
          <div class="state-icon">${ICON.spark}</div>
          <h3>Не получилось</h3>
          <p>${esc(message)}</p>
          <button class="btn btn-soft" id="btn-retry-action">${ICON.retry} Попробовать снова</button>
        </div>
      </div>`;
  }

  function homeView() {
    return `
      <div class="hero">
        <span class="hero-eyebrow">${ICON.spark} MP3 · обложки · плейлисты</span>
        <h1><span>SoundCloud</span>, YouTube и Spotify — музыка в MP3 одним кликом</h1>
        <p>Вставьте ссылку на трек, плейлист, видео или профиль. Выберите нужное галочками — обложки и MP3 приложение сделает само.</p>
        <div class="hero-cards">
          <div class="hero-card">
            <div class="hc-icon">${ICON.download}</div>
            <h3>MP3 с обложкой</h3>
            <p>Каждый трек конвертируется в MP3, обложка вшивается в файл и сохраняется рядом.</p>
          </div>
          <div class="hero-card">
            <div class="hc-icon">${ICON.heart}</div>
            <h3>Лайки и плейлисты</h3>
            <p>Подключите аккаунт — увидите свою коллекцию лайков и все плейлисты.</p>
          </div>
          <div class="hero-card">
            <div class="hc-icon">${ICON.folder}</div>
            <h3>Папка на плейлист</h3>
            <p>Треки плейлиста складываются в отдельную папку с обложкой и нумерацией.</p>
          </div>
        </div>
      </div>`;
  }

  const SOURCE_LABEL = { soundcloud: 'SoundCloud', youtube: 'YouTube', spotify: 'Spotify' };

  function resourceLabel(source, resource) {
    if (source === 'youtube' && resource === 'tracks') return 'Видео';
    return RESOURCE_LABELS[resource] || 'Треки';
  }

  function sourceBadge(source) {
    if (!source || source === 'soundcloud') return '';
    return `<span class="source-badge ${source === 'youtube' ? 'yt' : 'sp'}">${SOURCE_LABEL[source]}</span>`;
  }

  function listView(view) {
    const tracks = view.entries.filter((e) => e.type === 'track');
    const playlists = view.entries.filter((e) => e.type === 'playlist');
    // Вкладка «Плейлисты» показывает сами плейлисты, а не треки —
    // поэтому счётчик должен считать плейлисты, иначе получается «0 треков».
    const isPlaylistList = view.resource === 'playlists';
    const itemCount = isPlaylistList ? playlists.length : tracks.length;
    const itemWord = isPlaylistList
      ? plural(itemCount, ['плейлист', 'плейлиста', 'плейлистов'])
      : plural(itemCount, ['трек', 'трека', 'треков']);
    const totalDuration = tracks.reduce((sum, t) => sum + (Number(t.duration) || 0), 0);
    const kindLabel =
      view.kind === 'playlist'
        ? view.playlist && view.playlist.isAlbum
          ? 'Альбом'
          : 'Плейлист'
        : view.kind === 'user'
          ? 'Профиль'
          : view.kind === 'search'
            ? 'Поиск'
            : 'Трек';
    const sourceLabel = view.source && view.source !== 'soundcloud' ? ` · ${SOURCE_LABEL[view.source]}` : '';

    const cover = view.artwork || (view.entries[0] && view.entries[0].artwork);
    const subtitleBits = [];
    if (view.kind === 'playlist') {
      subtitleBits.push(`${tracks.length} ${plural(tracks.length, ['трек', 'трека', 'треков'])}`);
      if (totalDuration) subtitleBits.push(fmtTotal(totalDuration));
      if (view.playlist && view.playlist.artist) subtitleBits.push(view.playlist.artist);
    } else if (view.kind === 'user') {
      const label = resourceLabel(view.source, view.resource);
      subtitleBits.push(label);
      if (itemCount) subtitleBits.push(`${itemCount} ${itemWord}`);
      if (totalDuration) subtitleBits.push(fmtTotal(totalDuration));
    } else if (view.kind === 'search') {
      subtitleBits.push(`${tracks.length} результатов`);
    } else {
      subtitleBits.push(view.subtitle || '');
      if (totalDuration) subtitleBits.push(fmtDuration(totalDuration));
    }

    const externalUrl =
      (view.playlist && view.playlist.url) || (view.user && view.user.url) || (view.track && view.track.url);

    let userResources = [];
    if (view.kind === 'user') {
      if (view.source === 'youtube') {
        userResources = ['tracks', 'playlists'];
      } else if (view.source === 'spotify') {
        const own =
          state.spotify.user && view.user && String(state.spotify.user.id) === String(view.user.id);
        userResources = own ? ['likes', 'playlists'] : ['playlists'];
      } else {
        userResources = ['tracks', 'likes', 'playlists'];
      }
    }

    const tabs =
      userResources.length > 1
        ? `<div class="tabs-inline" id="user-tabs">
             ${userResources
               .map(
                 (r) =>
                   `<button data-resource="${r}" class="${view.resource === r ? 'active' : ''}">${resourceLabel(
                     view.source,
                     r
                   )}</button>`
               )
               .join('')}
           </div>`
        : '';

    const rows =
      view.entries.length > 0
        ? view.entries.map((entry) => (entry.type === 'playlist' ? playlistRow(entry) : trackRow(entry))).join('')
        : `<div class="state-card" style="border:0;border-radius:0;background:transparent;padding:44px 20px">
             <div class="state-icon">${ICON.spark}</div>
             <h3>Здесь пока пусто</h3>
             <p>${
               view.kind === 'user' && view.source === 'youtube' && view.resource === 'playlists'
                 ? 'На этом канале нет публичных плейлистов.'
                 : view.resource === 'playlists'
                    ? '????? ??? ??????????.'
                    : view.kind === 'user' && view.resource === 'likes'
                   ? 'У этого профиля нет лайков или они скрыты настройками приватности.'
                   : 'Не нашлось ни одного трека по этой ссылке.'
             }</p>
           </div>`;

    const canDownloadAll = tracks.length > 0 && view.resource !== 'playlists';

    return `
      <div class="view">
        ${view.notice ? `<div class="notice-card">${ICON.spark}<span>${esc(view.notice)}</span></div>` : ''}
        <div class="list-head">
          <div class="list-cover${view.kind === 'user' ? ' round' : ''}">
            ${cover ? `<img src="${esc(cover)}" alt="" onerror="this.style.display='none'"/>` : ''}
          </div>
          <div class="list-info">
            <div class="list-kicker">${kindLabel}${sourceLabel}</div>
            <h2>${esc(view.title || 'Без названия')}</h2>
            <div class="list-meta">
              ${subtitleBits.filter(Boolean).map((b) => `<span>${esc(b)}</span>`).join('<span class="dot">·</span>')}
              ${
                externalUrl
                  ? `<a class="meta-link" href="${esc(externalUrl)}" target="_blank" rel="noopener">${ICON.external} ${
                      view.source === 'youtube' ? 'На YouTube' : view.source === 'spotify' ? 'В Spotify' : 'На SoundCloud'
                    }</a>`
                  : ''
              }
            </div>
          </div>
          <div class="list-actions">
            ${
              canDownloadAll
                ? `<button class="btn btn-primary" id="btn-download-all">${ICON.download} Скачать всё</button>`
                : ''
            }
          </div>
        </div>
        ${tabs}
        <div class="list-toolbar">
          ${
            isPlaylistList
              ? ''
              : `<label class="check-all">
            <span class="tcheck">
              <input type="checkbox" id="select-all" />
              <span class="box"><svg viewBox="0 0 24 24"><use href="#i-check"/></svg></span>
            </span>
            Выбрать все
          </label>`
          }
          <span class="count" id="list-count">${itemCount} ${itemWord}</span>
          <span class="spacer"></span>
          ${
            view.kind === 'search' && view.query
              ? `<span class="count">по запросу «${esc(view.query)}»</span>`
              : ''
          }
        </div>
        <div class="tracks" id="tracks">${rows}</div>
        ${
          view.next
            ? `<div class="list-more"><button class="btn btn-soft" id="btn-more">Показать ещё</button></div>`
            : ''
        }
      </div>`;
  }

  function trackRow(track) {
    const selected = state.selected.has(track.url);
    return `
      <div class="track${selected ? ' selected' : ''}" data-url="${esc(track.url)}" role="button" tabindex="0">
        <label class="tcheck" title="Выбрать">
          <input type="checkbox" class="row-check" ${selected ? 'checked' : ''} />
          <span class="box"><svg viewBox="0 0 24 24"><use href="#i-check"/></svg></span>
        </label>
        <div class="track-art">
          ${track.artwork ? `<img src="${esc(track.artwork)}" alt="" loading="lazy" onerror="this.style.display='none'"/>` : ''}
        </div>
        <div class="track-main">
          <div class="track-title" title="${esc(track.title)}">${esc(track.title)}</div>
          <div class="track-sub">${esc(track.artist)}${track.genre ? ' · ' + esc(track.genre) : ''}</div>
        </div>
        ${track.premium ? '<span class="badge badge-go">Go+</span>' : sourceBadge(track.source) || '<span></span>'}
        <span class="track-time">${fmtDuration(track.duration)}</span>
        <button class="icon-btn t-dl" title="Скачать этот трек">${ICON.download}</button>
      </div>`;
  }

  function playlistRow(playlist) {
    return `
      <button class="track track-link" data-open-url="${esc(playlist.url)}" type="button">
        <span></span>
        <div class="track-art">
          ${playlist.artwork ? `<img src="${esc(playlist.artwork)}" alt="" loading="lazy" onerror="this.style.display='none'"/>` : ''}
        </div>
        <div class="track-main">
          <div class="track-title">${esc(playlist.title)}</div>
          <div class="track-sub">${esc(playlist.artist)}</div>
        </div>
        <span class="badge badge-playlist">${playlist.isAlbum ? 'Альбом' : 'Плейлист'}${Number(playlist.trackCount) > 0 ? ' · ' + playlist.trackCount : ''}</span>
        <span></span>
        <svg class="chev" viewBox="0 0 24 24"><use href="#i-chevron"/></svg>
      </button>`;
  }

  /* ----------------------------- выделение ----------------------------- */

  function toggleSelect(url) {
    if (!url) return;
    if (state.selected.has(url)) state.selected.delete(url);
    else state.selected.add(url);
    updateRowSelection(url);
    updateSelectionBar();
    syncSelectAll();
  }

  function updateRowSelection(url) {
    const row = $(`.track[data-url="${cssEscape(url)}"]`);
    if (!row) return;
    const on = state.selected.has(url);
    row.classList.toggle('selected', on);
    const check = row.querySelector('.row-check');
    if (check) check.checked = on;
  }

  function cssEscape(value) {
    if (window.CSS && CSS.escape) return CSS.escape(value);
    return String(value).replace(/["\\]/g, '\\$&');
  }

  function selectedTracks() {
    if (!state.view) return [];
    return state.view.entries.filter((e) => e.type === 'track' && state.selected.has(e.url));
  }

  function updateSelectionBar() {
    const bar = $('#selection-bar');
    const tracks = selectedTracks();
    const total = tracks.reduce((sum, t) => sum + (Number(t.duration) || 0), 0);
    if (!tracks.length) {
      bar.classList.remove('visible');
      bar.hidden = true;
      return;
    }
    $('#sel-count').textContent = String(tracks.length);
    $('#sel-word').textContent = plural(tracks.length, ['трек', 'трека', 'треков']);
    $('#sel-duration').textContent = fmtTotal(total);
    $('#btn-download-label').textContent = `Скачать ${tracks.length}`;
    bar.hidden = false;
    requestAnimationFrame(() => bar.classList.add('visible'));
  }

  function syncSelectAll() {
    const box = $('#select-all');
    if (!box || !state.view) return;
    const tracks = state.view.entries.filter((e) => e.type === 'track');
    const selected = tracks.filter((t) => state.selected.has(t.url)).length;
    box.checked = tracks.length > 0 && selected === tracks.length;
    box.indeterminate = selected > 0 && selected < tracks.length;
    const count = $('#list-count');
    if (count) {
      const word = plural(tracks.length, ['трек', 'трека', 'треков']);
      count.textContent =
        selected > 0 ? `${selected} из ${tracks.length} ${word}` : `${tracks.length} ${word}`;
    }
  }

  function toggleSelectAll() {
    if (!state.view) return;
    const tracks = state.view.entries.filter((e) => e.type === 'track');
    const allSelected = tracks.length > 0 && tracks.every((t) => state.selected.has(t.url));
    if (allSelected) state.selected.clear();
    else tracks.forEach((t) => state.selected.add(t.url));
    // Обновляем только строки, без перерисовки всего списка — так прокрутка остаётся плавной.
    for (const row of document.querySelectorAll('.track[data-url]')) {
      const url = row.getAttribute('data-url');
      const on = state.selected.has(url);
      if (row.classList.contains('selected') !== on) row.classList.toggle('selected', on);
      const check = row.querySelector('.row-check');
      if (check && check.checked !== on) check.checked = on;
    }
    syncSelectAll();
    updateSelectionBar();
  }

  /* ------------------------------- загрузки ---------------------------- */

  function upsertJob(job) {
    const index = state.downloads.findIndex((j) => j.id === job.id);
    if (index >= 0) state.downloads[index] = job;
    else state.downloads.push(job);
  }

  function activeCount() {
    return state.downloads.filter((j) =>
      ['queued', 'downloading', 'processing'].includes(j.status)
    ).length;
  }

  function updateBadge() {
    const badge = $('#dl-badge');
    const count = activeCount();
    if (count > 0) {
      badge.hidden = false;
      badge.textContent = String(count);
    } else {
      badge.hidden = true;
    }
  }

  function jobStatus(job) {
    switch (job.status) {
      case 'queued':
        return 'В очереди';
      case 'downloading':
        return [
          `${job.progress}%`,
          job.speed || '',
          job.eta && job.eta !== 'Unknown' && job.eta !== 'NA' ? `осталось ${job.eta}` : '',
        ]
          .filter(Boolean)
          .join(' · ');
      case 'processing':
        return 'Конвертация в MP3…';
      case 'done':
        return job.fileSize ? `Готово · ${fmtBytes(job.fileSize)}` : 'Готово';
      case 'skipped':
        return 'Уже скачан ранее';
      case 'canceled':
        return 'Отменено';
      case 'error':
        return job.error || 'Ошибка';
      default:
        return job.status;
    }
  }

  function renderDownloads() {
    const signature = state.downloads
      .map((j) => `${j.id}:${j.status}:${j.error || ''}`)
      .concat(`h${state.history.length}`)
      .join('|');
    const list = $('#downloads-list');
    if (!list) return;
    if (signature !== state.downloadsSignature) {
      state.downloadsSignature = signature;
      list.innerHTML = downloadsMarkup();
    }
    // прогресс обновляем точечно, чтобы не дёргать DOM целиком
    for (const job of state.downloads) {
      const item = list.querySelector(`.dl-item[data-id="${job.id}"]`);
      if (!item) continue;
      const bar = item.querySelector('.dl-progress i');
      const sub = item.querySelector('.dl-sub');
      if (bar) bar.style.width = `${job.status === 'done' ? 100 : job.progress || 0}%`;
      if (sub) {
        sub.textContent = jobStatus(job);
        sub.classList.toggle('err', job.status === 'error');
      }
      const prog = item.querySelector('.dl-progress');
      if (prog) {
        prog.classList.toggle('done', job.status === 'done' || job.status === 'skipped');
        prog.classList.toggle('error', job.status === 'error');
      }
    }
    updateBadge();
    const active = activeCount();
    if ((state.prevActive || 0) > 0 && active === 0) {
      const failed = state.downloads.filter((j) => j.status === 'error').length;
      toast(
        failed
          ? `Очередь завершена. С ошибкой: ${failed} ${plural(failed, ['трек', 'трека', 'треков'])}`
          : 'Все загрузки готовы — приятного прослушивания!',
        failed ? 'info' : 'success'
      );
    }
    state.prevActive = active;
    const sub = $('#drawer-sub');
    if (sub) {
      sub.textContent = active
        ? `${active} в процессе`
        : state.downloads.length
          ? 'Очередь завершена'
          : 'Очередь пуста';
    }
  }

  function downloadsMarkup() {
    if (!state.downloads.length) {
      const recent = state.history.slice(0, 4);
      return `
        <div class="dl-empty">
          ${ICON.download}
          <div>Пока ничего не скачивалось.<br/>Выберите треки и нажмите «Скачать».</div>
        </div>
        ${
          recent.length
            ? `<div class="dl-recent-title">Недавно скачано</div>` +
              recent
                .map(
                  (h) => `
              <div class="dl-item dl-history">
                <div class="dl-art"></div>
                <div class="dl-main">
                  <div class="dl-title">${esc(h.title)}</div>
                  <div class="dl-sub">${esc(h.artist)}${h.playlistTitle ? ' · ' + esc(h.playlistTitle) : ''}</div>
                </div>
                <div class="dl-actions">
                  <button class="icon-btn" data-action="open" data-path="${esc(h.dir)}" data-file="${esc(h.file || '')}" title="Открыть папку">${ICON.folder}</button>
                </div>
              </div>`
                )
                .join('')
            : ''
        }`;
    }
    return state.downloads
      .map((job) => {
        const canCancel = ['queued', 'downloading', 'processing'].includes(job.status);
        const canRetry = ['error', 'canceled'].includes(job.status);
        return `
        <div class="dl-item" data-id="${job.id}">
          <div class="dl-art">${job.artwork ? `<img src="${esc(job.artwork)}" alt="" loading="lazy" onerror="this.style.display='none'"/>` : ''}</div>
          <div class="dl-main">
            <div class="dl-title" title="${esc(job.title)}">${esc(job.title)}</div>
            <div class="dl-sub${job.status === 'error' ? ' err' : ''}">${esc(jobStatus(job))}</div>
            <div class="dl-progress${job.status === 'done' || job.status === 'skipped' ? ' done' : ''}${job.status === 'error' ? ' error' : ''}">
              <i style="width:${job.status === 'done' ? 100 : job.progress || 0}%"></i>
            </div>
          </div>
          <div class="dl-actions">
            ${
              canCancel
                ? `<button class="icon-btn" data-action="cancel" data-id="${job.id}" title="Отменить">${ICON.close}</button>`
                : ''
            }
            ${
              canRetry
                ? `<button class="icon-btn" data-action="retry" data-id="${job.id}" title="Повторить">${ICON.retry}</button>`
                : ''
            }
            ${
              ['done', 'skipped'].includes(job.status)
                ? `<button class="icon-btn" data-action="open" data-path="${esc(job.dir)}" data-file="${esc(job.file || '')}" title="Открыть папку">${ICON.folder}</button>`
                : ''
            }
            ${
              !canCancel
                ? `<button class="icon-btn" data-action="remove" data-id="${job.id}" title="Убрать из очереди">${ICON.close}</button>`
                : ''
            }
          </div>
        </div>`;
      })
      .join('');
  }

  function openDrawer() {
    if (state.drawerOpen) return;
    state.drawerOpen = true;
    const drawer = $('#drawer');
    const backdrop = $('#drawer-backdrop');
    drawer.hidden = false;
    backdrop.hidden = false;
    requestAnimationFrame(() => {
      drawer.classList.add('visible');
      backdrop.classList.add('visible');
    });
    renderDownloads();
  }

  function closeDrawer() {
    state.drawerOpen = false;
    const drawer = $('#drawer');
    const backdrop = $('#drawer-backdrop');
    drawer.classList.remove('visible');
    backdrop.classList.remove('visible');
    setTimeout(() => {
      drawer.hidden = true;
      backdrop.hidden = true;
    }, 260);
  }

  /* ------------------------------- навигация --------------------------- */

  function playlistTitleForView() {
    const view = state.view;
    if (!view) return null;
    if (view.kind === 'playlist') return view.playlist ? view.playlist.title : view.title;
    if (view.kind === 'user' && view.user) {
      return `${view.user.username} — ${resourceLabel(view.source, view.resource)}`;
    }
    return null;
  }

  function detectSource(value) {
    if (/spotify\.com|spotify:/i.test(value)) return 'spotify';
    if (/youtube\.com|youtu\.be/i.test(value)) return 'youtube';
    return null;
  }

  async function openInput(raw) {
    const value = String(raw || '').trim();
    if (!value) return;
    const detected = detectSource(value);
    if (detected) setSourceTab(detected, false);
    $('#search-input').value = value;
    state.loading = true;
    state.error = null;
    state.lastAction = () => openInput(value);
    renderContent();
    try {
      if (/soundcloud\.com|snd\.sc|spotify\.com|spotify:|youtube\.com|youtu\.be|^https?:\/\//i.test(value)) {
        const view = await api('/api/resolve', { method: 'POST', body: { url: value, source: detected || undefined } });
        applyResolvedView(view);
      } else {
        const source = state.source || 'soundcloud';
        const res = await api(`/api/search?q=${encodeURIComponent(value)}&source=${source}`);
        applySearchView(value, res, source);
      }
    } catch (err) {
      if (err.status === 401 && detected === 'spotify') {
        state.spotify = { connected: false, user: null };
        state.spotifyPending = 'playlists';
        renderQuick();
        openSpotifyModal();
        state.error = null;
        toast(err.message, 'error', 7000);
      } else {
        state.error = spotifyErrorMessage(err.message);
      }
    } finally {
      state.loading = false;
      renderContent();
    }
  }

  function userMoreUrl(source, user, resource) {
    if (!user || user.id == null) return null;
    if (source === 'spotify') {
      return `/api/spotify/user?id=${encodeURIComponent(user.id)}&resource=${
        resource === 'likes' ? 'likes' : 'playlists'
      }`;
    }
    if (source === 'youtube') return null;
    return `/api/user?id=${encodeURIComponent(user.id)}&resource=${encodeURIComponent(resource || 'tracks')}`;
  }

  function applyResolvedView(view) {
    state.selected.clear();
    const source = view.source || 'soundcloud';
    if (view.type === 'track') {
      const first = (view.entries && view.entries[0]) || null;
      state.view = {
        kind: 'track',
        source,
        title: first ? first.title : view.title,
        subtitle: first ? first.artist : view.subtitle,
        artwork: (first && first.artwork) || view.artwork,
        artworkFull: (first && first.artworkFull) || view.artwork,
        entries: view.entries || [],
        next: null,
        more: view.more || null,
        track: view.track || first,
      };
    } else if (view.type === 'playlist') {
      state.view = {
        kind: 'playlist',
        source,
        title: view.title,
        subtitle: view.subtitle || null,
        artwork: view.artwork,
        artworkFull: view.artwork,
        entries: view.entries || [],
        next: view.next || null,
        more: view.more || null,
        playlist: view.playlist || { title: view.title, url: view.url || null, artist: view.subtitle },
      };
    } else if (view.type === 'user') {
      const user = view.user || null;
      const resource = view.resource || 'tracks';
      if (source === 'youtube' && user && user.url) state.youtubeProfileUrl = user.url;
      if (source === 'spotify' && user && user.url) state.spotifyProfileUrl = user.url;
      if (source === 'youtube' && state.pendingYoutubeProfile && user && user.url) {
        state.pendingYoutubeProfile = false;
        if (!state.youtubeProfileUrl) state.youtubeProfileUrl = user.url;
        api('/api/settings', { method: 'PUT', body: { youtubeProfileUrl: state.youtubeProfileUrl } }).catch(() => {});
        toast('Канал сохранён — теперь «Мой профиль» открывается в один клик.', 'success');
      }      state.view = {
        kind: 'user',
        source,
        title: view.title,
        subtitle: view.subtitle || null,
        artwork: view.artwork,
        artworkFull: view.artwork,
        entries: view.entries || [],
        next: view.next || null,
        more: view.more || userMoreUrl(source, user, resource),
        user,
        resource,
      };
    } else {
      state.view = null;
    }
  }

  function applySearchView(query, res, source) {
    state.selected.clear();
    state.view = {
      kind: 'search',
      source: source || 'soundcloud',
      title: `Поиск${source === 'youtube' ? ' на YouTube' : ''}: ${query}`,
      query,
      notice: res.notice || null,
      artwork: res.entries[0] ? res.entries[0].artwork : null,
      artworkFull: res.entries[0] ? res.entries[0].artworkFull : null,
      entries: res.entries || [],
      next: res.next || null,
      more: `/api/search?q=${encodeURIComponent(query)}&source=${encodeURIComponent(source || 'soundcloud')}`,
    };
  }
  async function loadMore() {
    const view = state.view;
    if (!view || !view.next || state.loadingMore) return;
    state.loadingMore = true;
    const btn = $('#btn-more');
    if (btn) {
      btn.disabled = true;
      btn.innerHTML = '<span class="spinner"></span> Загружаем…';
    }
    try {
      let res;
      if (view.more) {
        const sep = view.more.includes('?') ? '&' : '?';
        res = await api(`${view.more}${sep}cursor=${encodeURIComponent(view.next)}`);
      } else if (view.kind === 'user') {
        res = await api(
          `/api/user?id=${encodeURIComponent(view.user.id)}&resource=${view.resource}&cursor=${encodeURIComponent(view.next)}`
        );
      } else if (view.kind === 'search') {
        res = await api(
          `/api/search?q=${encodeURIComponent(view.query)}&source=${encodeURIComponent(
            view.source || 'soundcloud'
          )}&cursor=${encodeURIComponent(view.next)}`
        );
      } else {
        res = { entries: [], next: null };
      }
      const seen = new Set(view.entries.map((e) => e.url || `p${e.id}`));
      for (const entry of res.entries) {
        const key = entry.url || `p${entry.id}`;
        if (!seen.has(key)) {
          view.entries.push(entry);
          seen.add(key);
        }
      }
      view.next = res.next;
    } catch (err) {
      toast(err.message, 'error');
    } finally {
      state.loadingMore = false;
      renderContent();
    }
  }

  async function switchResource(resource) {
    const view = state.view;
    if (!view || view.kind !== 'user' || view.resource === resource) return;

    if (view.source === 'youtube') {
      const base = youtubeBaseUrl(view.user && view.user.url);
      if (!base) {
        toast('Не удалось определить ссылку на канал YouTube.', 'error');
        return;
      }
      await openInput(`${base}/${resource === 'playlists' ? 'playlists' : 'videos'}`);
      return;
    }

    state.loading = true;
    renderContent();
    try {
      const res =
        view.source === 'spotify'
          ? await api(
              `/api/spotify/user?id=${encodeURIComponent(view.user.id)}&resource=${
                resource === 'likes' ? 'likes' : 'playlists'
              }`
            )
          : await api(`/api/user?id=${encodeURIComponent(view.user.id)}&resource=${resource}`);
      const nextUser = res.user || view.user;
      applyResolvedView({
        type: 'user',
        source: view.source,
        title: (nextUser && nextUser.username) || view.title,
        subtitle: res.subtitle || view.subtitle,
        artwork: (nextUser && nextUser.avatar) || view.artwork,
        entries: res.entries,
        next: res.next,
        more: res.more,
        user: nextUser,
        resource: res.resource || resource,
      });
    } catch (err) {
      if (err.status === 401 && view.source === 'spotify') {
        state.spotify = { connected: false, user: null };
        renderQuick();
        openSpotifyModal();
      }
      toast(err.message, 'error');
    } finally {
      state.loading = false;
      renderContent();
    }
  }

  /* ------------------------------ скачивание --------------------------- */

  async function downloadItems(items) {
    if (!items || !items.length) return;
    const hasSpotify = items.some((t) => t.source === 'spotify');
    const body = {
      items: items.map((t) => ({
        url: t.url,
        title: t.title,
        artist: t.artist,
        artwork: t.artwork,
        artworkFull: t.artworkFull,
        duration: t.duration,
        source: t.source || 'soundcloud',
      })),
      playlistTitle: playlistTitleForView(),
      playlistArtwork: (state.view && state.view.artworkFull) || null,
      quality: $('#sel-quality') ? $('#sel-quality').value : state.settings && state.settings.quality,
    };
    const button = $('#btn-download-selected');
    const label = $('#btn-download-label');
    const originalLabel = label ? label.textContent : '';
    if (hasSpotify && button) {
      button.disabled = true;
      if (label) label.textContent = 'Ищем на YouTube…';
    }
    try {
      const res = await api('/api/downloads', { method: 'POST', body });
      toast(
        `Добавлено ${res.total} ${plural(res.total, ['трек', 'трека', 'треков'])} в очередь`,
        'success'
      );
      state.selected.clear();
      updateSelectionBar();
      renderContent();
      openDrawer();
    } catch (err) {
      toast(err.message, 'error', 7000);
    } finally {
      if (button) button.disabled = false;
      if (label && originalLabel) label.textContent = originalLabel;
      updateSelectionBar();
    }
  }

  /* ------------------------------- настройки --------------------------- */

  function setFolderValue(path) {
    const dir = String(path || '');
    const input = $('#set-folder');
    const text = $('#set-folder-text');
    if (input) input.value = dir;
    if (text) {
      text.textContent = dir ? dir.replace(/\\/g, '\\\u200b') : 'не выбрана';
      text.title = dir;
    }
  }

  function applySettingsToForm() {
    const s = state.settings || {};
    setFolderValue(s.downloadDir || '');
    $('#set-embed').checked = s.embedCover !== false;
    $('#set-cover-file').checked = s.savePlaylistCover !== false;
    $('#set-folder-per-playlist').checked = s.folderPerPlaylist !== false;
    $('#set-template').value = s.filenameTemplate || '{index} - {artist} - {title}';
    state.settingsQuality = s.quality || '320';
    $$('#set-quality button').forEach((b) => b.classList.toggle('active', b.dataset.q === state.settingsQuality));
    $('#sel-quality').value = s.quality || '320';
  }

  async function saveSettingsForm() {
    const btn = $('#btn-save-settings');
    btn.disabled = true;
    btn.innerHTML = '<span class="spinner"></span> Сохраняем…';
    try {
      const res = await api('/api/settings', {
        method: 'PUT',
        body: {
          downloadDir: $('#set-folder').value.trim(),
          quality: state.settingsQuality,
          embedCover: $('#set-embed').checked,
          savePlaylistCover: $('#set-cover-file').checked,
          folderPerPlaylist: $('#set-folder-per-playlist').checked,
          filenameTemplate: $('#set-template').value.trim(),
        },
      });
      state.settings = res.settings;
      $('#sel-quality').value = res.settings.quality;
      toast('Настройки сохранены', 'success');
      closeModal('modal-settings');
    } catch (err) {
      toast(err.message, 'error');
    } finally {
      btn.disabled = false;
      btn.textContent = 'Сохранить';
    }
  }

  /* -------------------------------- аккаунт ---------------------------- */

  async function openAuthModal() {
    openModal('modal-auth');
    $('#auth-error').hidden = true;
    if (!state.browsers.length) {
      $('#browser-list').innerHTML = '<div class="muted">Ищем браузеры…</div>';
      try {
        const res = await api('/api/auth/browsers');
        state.browsers = res.browsers || [];
      } catch {
        state.browsers = [];
      }
    }
    renderBrowserList();
  }

  function renderBrowserList() {
    const root = $('#browser-list');
    if (!state.browsers.length) {
      root.innerHTML =
        '<div class="muted">Браузеры не найдены. Войдите на soundcloud.com в любом браузере или используйте вкладку «Вставить токен».</div>';
      return;
    }
    root.innerHTML = state.browsers
      .map(
        (b) =>
          `<button class="browser-btn" data-browser="${esc(b.id)}">${ICON.user} ${esc(b.name)}</button>`
      )
      .join('');
  }

  function showAuthError(message) {
    const el = $('#auth-error');
    el.textContent = message;
    el.hidden = false;
  }

  async function connectViaBrowser(browser, button) {
    const original = button.innerHTML;
    button.disabled = true;
    button.innerHTML = '<span class="spinner"></span> Подключаем…';
    $('#auth-error').hidden = true;
    try {
      const res = await api('/api/auth/browser', { method: 'POST', body: { browser } });
      state.auth = { connected: true, user: res.user };
      renderAuth();
      renderQuick();
      closeModal('modal-auth');
      toast(`Подключено: ${res.user.username}`, 'success');
    } catch (err) {
      showAuthError(err.message);
      button.disabled = false;
      button.innerHTML = original;
    }
  }

  async function connectViaToken() {
    const text = $('#token-input').value.trim();
    if (!text) {
      showAuthError('Вставьте токен или строку cookie.');
      return;
    }
    const btn = $('#btn-connect-token');
    const original = btn.textContent;
    btn.disabled = true;
    btn.innerHTML = '<span class="spinner"></span> Проверяем…';
    $('#auth-error').hidden = true;
    try {
      const res = await api('/api/auth/token', { method: 'POST', body: { text } });
      state.auth = { connected: true, user: res.user };
      renderAuth();
      renderQuick();
      closeModal('modal-auth');
      toast(`Подключено: ${res.user.username}`, 'success');
    } catch (err) {
      showAuthError(err.message);
      btn.disabled = false;
      btn.textContent = original;
    }
  }

  async function logout() {
    try {
      await api('/api/auth/logout', { method: 'POST' });
      state.auth = { connected: false, user: null };
      renderAuth();
      renderQuick();
      toast('Аккаунт отключён');
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  /* ------------------------------- Spotify ----------------------------- */

  function runAction(fn) {
    state.loading = true;
    state.error = null;
    state.lastAction = fn;
    renderContent();
    fn()
      .catch((err) => {
        state.error = err.message;
      })
      .finally(() => {
        state.loading = false;
        renderContent();
      });
  }

  async function loadSpotifyView(resource) {
    if (!state.spotify.connected) {
      state.spotifyPending = resource;
      openSpotifyModal();
      return;
    }
    state.loading = true;
    state.error = null;
    state.lastAction = () => loadSpotifyView(resource);
    renderContent();
    try {
      const res = await api(`/api/spotify/me?resource=${resource === 'likes' ? 'likes' : 'playlists'}`);
      applyResolvedView(res);
    } catch (err) {
      if (err.status === 401) {
        state.spotify = { connected: false, user: null };
        state.spotifyPending = resource;
        renderQuick();
        openSpotifyModal();
        state.error = null;
        toast(err.message, 'error', 7000);
      } else {
        state.error = spotifyErrorMessage(err.message);
      }
    } finally {
      state.loading = false;
      renderContent();
    }
  }

  async function openSpotifyModal() {
    openModal('modal-spotify');
    const error = $('#spotify-error');
    if (error) error.hidden = true;
    renderSpotifyConnected();
    if (!state.browsers.length) {
      const root = $('#sp-browser-list');
      if (root) root.innerHTML = '<div class="muted">Ищем браузеры…</div>';
      try {
        const res = await api('/api/spotify/browsers');
        state.browsers = res.browsers || [];
      } catch {
        state.browsers = [];
      }
    }
    renderSpotifyBrowsers();
  }

  function renderSpotifyBrowsers() {
    const root = $('#sp-browser-list');
    if (!root) return;
    if (!state.browsers.length) {
      root.innerHTML =
        '<div class="muted">Браузеры не найдены. Войдите на open.spotify.com в браузере или используйте вкладку «Вставить cookie».</div>';
      return;
    }
    root.innerHTML = state.browsers
      .map(
        (b) =>
          `<button class="browser-btn sp-browser-btn" data-browser="${esc(b.id)}">${ICON.user} ${esc(
            b.name
          )}</button>`
      )
      .join('');
  }

  function renderSpotifyConnected() {
    const root = $('#spotify-connected');
    if (!root) return;
    const { connected, user } = state.spotify;
    if (!connected || !user) {
      root.hidden = true;
      root.innerHTML = '';
      return;
    }
    root.hidden = false;
    root.innerHTML = `
      ${quickAvatar(user)}
      <div class="connected-main">
        <b>${esc(user.username)}</b>
        <span>Spotify подключён</span>
      </div>
      <button class="btn btn-soft btn-sm" id="btn-spotify-logout">Отключить</button>`;
  }

  function spotifyErrorMessage(message) {
    const text = message || '';
    if (
      /error sending request|Не удалось связаться со Spotify|Сетевая ошибка при обращении к Spotify|tls|handshake|certificate/i.test(
        text
      )
    ) {
      return (
        'Не удалось соединиться со Spotify. Проверьте интернет и включите VPN ' +
        'или системный прокси: Spotify недоступен в некоторых регионах.'
      );
    }
    return text;
  }

  function showSpotifyError(message) {
    const el = $('#spotify-error');
    if (!el) return;
    el.textContent = spotifyErrorMessage(message);
    el.hidden = !message;
  }

  function applySpotifyUser(user) {
    state.spotify = { connected: true, user };
    if (user && user.url) state.spotifyProfileUrl = user.url;
    renderQuick();
    renderSpotifyConnected();
  }

  function afterSpotifyConnect(user) {
    applySpotifyUser(user);
    closeModal('modal-spotify');
    toast(`Spotify подключён: ${user.username}`, 'success');
    const pending = state.spotifyPending;
    state.spotifyPending = null;
    if (pending) loadSpotifyView(pending);
  }

  async function connectSpotifyViaBrowser(browser, button) {
    const original = button.innerHTML;
    button.disabled = true;
    button.innerHTML = '<span class="spinner"></span> Подключаем…';
    showSpotifyError('');
    try {
      const res = await api('/api/spotify/browser', { method: 'POST', body: { browser } });
      afterSpotifyConnect(res.user);
    } catch (err) {
      showSpotifyError(err.message);
      button.disabled = false;
      button.innerHTML = original;
    }
  }

  async function connectSpotifyViaCookie() {
    const input = $('#sp-token-input');
    let text = input ? input.value.trim() : '';
    if (!text) {
      showSpotifyError('Вставьте cookie sp_dc или строку Cookie целиком.');
      return;
    }

    // Экспорт из расширений вроде Cookie-Editor — JSON-массив объектов.
    try {
      const parsed = JSON.parse(text);
      const list = Array.isArray(parsed) ? parsed : [parsed];
      const found = list.find((item) => item && (item.name === 'sp_dc' || item.Name === 'sp_dc'));
      if (found) text = `sp_dc=${found.value ?? found.Value ?? ''}`;
    } catch {}

    if (!/sp_dc\s*=/i.test(text) && !/^[A-Za-z0-9._%+-]{20,}$/.test(text)) {
      showSpotifyError(
        'В этой строке нет sp_dc. Cookie sp_dc — HttpOnly, поэтому copy(document.cookie) ' +
          'её не показывает. Откройте F12 → Application → Cookies → https://open.spotify.com → sp_dc, ' +
          'либо скопируйте заголовок Cookie целиком из вкладки Network.'
      );
      return;
    }
    const btn = $('#btn-connect-spotify');
    const original = btn.textContent;
    btn.disabled = true;
    btn.innerHTML = '<span class="spinner"></span> Проверяем…';
    showSpotifyError('');
    try {
      const res = await api('/api/spotify/connect', { method: 'POST', body: { text } });
      afterSpotifyConnect(res.user);
    } catch (err) {
      showSpotifyError(err.message);
      btn.disabled = false;
      btn.textContent = original;
    }
  }

  async function logoutSpotify() {
    try {
      await api('/api/spotify/logout', { method: 'POST' });
      state.spotify = { connected: false, user: null };
      renderQuick();
      renderSpotifyConnected();
      toast('Spotify отключён');
    } catch (err) {
      toast(err.message, 'error');
    }
  }

  function handleQuick(action) {
    switch (action) {
      case 'likes':
        runAction(() => api('/api/me/likes').then((res) => applyMyView('likes', res)));
        return;
      case 'playlists':
        runAction(() => api('/api/me/playlists').then((res) => applyMyView('playlists', res)));
        return;
      case 'profile':
        runAction(async () => {
          const status = await api('/api/auth/status');
          if (!status.user || !status.user.url) {
            openAuthModal();
            return;
          }
          await openInput(status.user.url);
        });
        return;
      case 'connect-sc':
        openAuthModal();
        return;
      case 'yt-paste':
        focusPaste('youtube');
        return;
      case 'yt-profile':
        openYouTubeProfile('videos');
        return;
      case 'yt-playlists':
        openYouTubeProfile('playlists');
        return;
      case 'sp-likes':
        loadSpotifyView('likes');
        return;
      case 'sp-paste':
        focusPaste('spotify');
        return;
      case 'sp-profile':
      case 'sp-playlists':
        loadSpotifyView('playlists');
        return;
      case 'sp-account':
        openSpotifyModal();
        return;
      default:
        return;
    }
  }

  /* --------------------------------- SSE -------------------------------- */

  function connectSSE() {
    let source;
    try {
      source = new EventSource('/api/events');
    } catch {
      return;
    }
    source.addEventListener('state', (event) => {
      try {
        const data = JSON.parse(event.data);
        state.downloads = data.jobs || [];
        state.history = data.history || [];
        renderDownloads();
        const historyModal = $('#modal-history');
        if (historyModal && !historyModal.hidden) loadHistory();
      } catch {
        /* ignore */
      }
    });
    source.addEventListener('job', (event) => {
      try {
        upsertJob(JSON.parse(event.data));
        renderDownloads();
      } catch {
        /* ignore */
      }
    });
    source.addEventListener('auth', (event) => {
      try {
        state.auth = JSON.parse(event.data);
        renderAuth();
        renderQuick();
      } catch {
        /* ignore */
      }
    });
    source.addEventListener('spotify', (event) => {
      try {
        state.spotify = JSON.parse(event.data);
        renderQuick();
        renderSpotifyConnected();
      } catch {
        /* ignore */
      }
    });
  }

  /* ------------------------------- события ----------------------------- */

  function bindEvents() {
    $('#search-form').addEventListener('submit', (event) => {
      event.preventDefault();
      openInput($('#search-input').value);
    });

    $('#brand').addEventListener('click', (event) => {
      event.preventDefault();
      state.view = null;
      state.error = null;
      state.selected.clear();
      $('#search-input').value = '';
      renderContent();
    });

    document.addEventListener('click', (event) => {
      const target = event.target;

      const sourceTab = target.closest('.source-tab');
      if (sourceTab) {
        setSourceTab(sourceTab.dataset.source);
        return;
      }

      const connectBtn = target.closest('#btn-connect');
      if (connectBtn) {
        openAuthModal();
        return;
      }

      const accountBtn = target.closest('#btn-account');
      if (accountBtn) {
        event.stopPropagation();
        const menu = $('#auth-menu');
        if (menu) menu.hidden = !menu.hidden;
        return;
      }
      if (!target.closest('#auth-menu')) {
        const menu = $('#auth-menu');
        if (menu) menu.hidden = true;
      }

      const logoutBtn = target.closest('#btn-logout');
      if (logoutBtn) {
        logout();
        return;
      }

      const quick = target.closest('[data-quick]');
      if (quick) {
        handleQuick(quick.dataset.quick);
        return;
      }

      const tab = target.closest('#user-tabs button');
      if (tab) {
        switchResource(tab.dataset.resource);
        return;
      }

      const more = target.closest('#btn-more');
      if (more) {
        loadMore();
        return;
      }

      const downloadAll = target.closest('#btn-download-all');
      if (downloadAll && state.view) {
        const tracks = state.view.entries.filter((e) => e.type === 'track');
        downloadItems(tracks);
        return;
      }

      const checkAll = target.closest('.check-all');
      if (checkAll) {
        event.preventDefault();
        toggleSelectAll();
        return;
      }

      const rowCheck = target.closest('.tcheck');
      if (rowCheck) {
        const row = rowCheck.closest('.track[data-url]');
        if (row) {
          event.preventDefault();
          toggleSelect(row.dataset.url);
        }
        return;
      }

      const trackRowEl = target.closest('.track[data-url]');
      if (trackRowEl) {
        if (target.closest('.t-dl')) {
          const entry = state.view.entries.find((e) => e.url === trackRowEl.dataset.url);
          if (entry) downloadItems([entry]);
          return;
        }
        if (target.closest('a')) return;
        toggleSelect(trackRowEl.dataset.url);
        return;
      }

      const openRow = target.closest('[data-open-url]');
      if (openRow) {
        openInput(openRow.dataset.openUrl);
        return;
      }

      const retry = target.closest('#btn-retry-action');
      if (retry && state.lastAction) {
        state.error = null;
        state.lastAction();
        return;
      }

      const pickQuality = target.closest('#set-quality button');
      if (pickQuality) {
        state.settingsQuality = pickQuality.dataset.q;
        $$('#set-quality button').forEach((b) => b.classList.toggle('active', b === pickQuality));
        return;
      }

      const spotifyBrowser = target.closest('.sp-browser-btn');
      if (spotifyBrowser) {
        connectSpotifyViaBrowser(spotifyBrowser.dataset.browser, spotifyBrowser);
        return;
      }

      const browserBtn = target.closest('.browser-btn');
      if (browserBtn) {
        connectViaBrowser(browserBtn.dataset.browser, browserBtn);
        return;
      }

      const spotifyLogout = target.closest('#btn-spotify-logout');
      if (spotifyLogout) {
        logoutSpotify();
        return;
      }

      const tabBtn = target.closest('.tab');
      if (tabBtn) {
        const scope = tabBtn.closest('.modal') || document;
        $$('.tab', scope).forEach((t) => t.classList.toggle('active', t === tabBtn));
        $$('.tab-panel', scope).forEach((p) =>
          p.classList.toggle('active', p.dataset.panel === tabBtn.dataset.tab)
        );
        return;
      }

      const closeBtn = target.closest('[data-close]');
      if (closeBtn) {
        closeModal(closeBtn.dataset.close);
        return;
      }

      if (target.classList && target.classList.contains('modal-backdrop')) {
        closeModal(target.id);
        return;
      }

      const hAction = target.closest('[data-hact]');
      if (hAction) {
        handleHistoryAction(hAction);
        return;
      }

      const cmpAction = target.closest('[data-cmp-action]');
      if (cmpAction) {
        componentAction(cmpAction.dataset.cmpAction, cmpAction.dataset.component);
        return;
      }

      const dlAction = target.closest('[data-action]');
      if (dlAction) {
        handleDownloadAction(dlAction);
        return;
      }
    });

    $('#btn-clear-selection').addEventListener('click', () => {
      state.selected.clear();
      renderContent();
    });

    $('#btn-download-selected').addEventListener('click', () => {
      downloadItems(selectedTracks());
    });

    $('#sel-quality').addEventListener('change', (event) => {
      const quality = event.target.value;
      if (state.settings) {
        state.settings.quality = quality;
        api('/api/settings', { method: 'PUT', body: { quality } }).catch(() => {});
      }
    });

    $('#btn-downloads').addEventListener('click', () => {
      if (state.drawerOpen) closeDrawer();
      else openDrawer();
    });

    $('#btn-close-drawer').addEventListener('click', closeDrawer);
    $('#drawer-backdrop').addEventListener('click', closeDrawer);

    $('#btn-clear-finished').addEventListener('click', async () => {
      try {
        await api('/api/downloads/clear', { method: 'POST' });
      } catch (err) {
        toast(err.message, 'error');
      }
    });

    $('#btn-clear-all').addEventListener('click', async () => {
      if (!confirm('Очистить всю очередь? Активные загрузки будут остановлены, незавершённые файлы удалены.')) {
        return;
      }
      try {
        await api('/api/downloads/clear-all', { method: 'POST' });
      } catch (err) {
        toast(err.message, 'error');
      }
    });

    $('#btn-history').addEventListener('click', openHistory);

    ['#history-search', '#history-source', '#history-status', '#history-sort'].forEach((selector) => {
      const el = $(selector);
      if (!el) return;
      el.addEventListener('input', renderHistory);
      el.addEventListener('change', renderHistory);
    });

    $('#btn-history-clear').addEventListener('click', async () => {
      if (!confirm('Очистить всю историю? Музыкальные файлы останутся на диске.')) return;
      try {
        await api('/api/history', { method: 'DELETE' });
        state.historyItems = [];
        renderHistory();
        toast('История очищена, файлы остались');
      } catch (err) {
        toast(err.message, 'error');
      }
    });

    $('#btn-update-now').addEventListener('click', installUpdate);
    $('#btn-update-later').addEventListener('click', () => {
      const banner = $('#update-banner');
      if (banner) banner.hidden = true;
    });

    $('#btn-components-check').addEventListener('click', checkComponents);
    $('#btn-open-logs').addEventListener('click', async () => {
      try {
        await api('/api/logs/open', { method: 'POST' });
      } catch (err) {
        toast(err.message, 'error');
      }
    });
    $('#btn-copy-diag').addEventListener('click', copyDiagnostics);

    $('#btn-open-downloads').addEventListener('click', async (event) => {
      const btn = event.currentTarget;
      if (btn.dataset.busy === '1') return;
      btn.dataset.busy = '1';
      btn.disabled = true;
      try {
        await api('/api/open-folder', { method: 'POST', body: {} });
      } catch (err) {
        toast(err.message, 'error', 7000);
      } finally {
        delete btn.dataset.busy;
        btn.disabled = false;
      }
    });

    $('#btn-settings').addEventListener('click', () => {
      applySettingsToForm();
      openModal('modal-settings');
      loadComponents();
      checkAppUpdate(false);
    });

    $('#btn-save-settings').addEventListener('click', saveSettingsForm);

    $('#btn-pick-folder').addEventListener('click', async () => {
      const btn = $('#btn-pick-folder');
      btn.disabled = true;
      btn.textContent = 'Открываем…';
      try {
        const res = await api('/api/pick-folder', { method: 'POST' });
        if (res.path) setFolderValue(res.path);
      } catch (err) {
        toast(err.message, 'error');
      } finally {
        btn.disabled = false;
        btn.textContent = 'Изменить…';
      }
    });

    $('#btn-open-folder').addEventListener('click', async () => {
      const target = $('#set-folder').value;
      try {
        await api('/api/open-folder', { method: 'POST', body: { path: target } });
      } catch (err) {
        toast(err.message, 'error');
      }
    });

    $$('.modal-close').forEach((btn) => {
      btn.addEventListener('click', () => closeModal(btn.dataset.close || btn.closest('.modal-backdrop').id));
    });

    $('#btn-connect-token').addEventListener('click', connectViaToken);
    $('#token-input').addEventListener('keydown', (event) => {
      if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
        event.preventDefault();
        connectViaToken();
      }
    });

    $('#btn-connect-spotify').addEventListener('click', connectSpotifyViaCookie);
    $('#sp-token-input').addEventListener('keydown', (event) => {
      if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
        event.preventDefault();
        connectSpotifyViaCookie();
      }
    });

    document.addEventListener('keydown', (event) => {
      if (event.key === 'Escape') {
        const openModalEl = $$('.modal-backdrop.visible').pop();
        if (openModalEl) {
          closeModal(openModalEl.id);
          return;
        }
        if (state.drawerOpen) closeDrawer();
        return;
      }
      if (event.key === '/' && document.activeElement !== $('#search-input')) {
        event.preventDefault();
        $('#search-input').focus();
      }
    });

    document.addEventListener('keydown', (event) => {
      const row = event.target.closest && event.target.closest('.track[data-url]');
      if (!row) return;
      if (event.key === ' ' || event.key === 'Enter') {
        event.preventDefault();
        toggleSelect(row.dataset.url);
      }
    });
  }

  async function handleDownloadAction(button) {
    const action = button.dataset.action;
    if (action === 'cancel') {
      try {
        await api(`/api/downloads/${button.dataset.id}/cancel`, { method: 'POST' });
      } catch (err) {
        toast(err.message, 'error');
      }
      return;
    }
    if (action === 'retry') {
      try {
        await api(`/api/downloads/${button.dataset.id}/retry`, { method: 'POST' });
        openDrawer();
      } catch (err) {
        toast(err.message, 'error');
      }
      return;
    }
    if (action === 'open') {
      try {
        const body = {};
        if (button.dataset.path) body.path = button.dataset.path;
        if (button.dataset.file) body.file = button.dataset.file;
        await api('/api/open-folder', { method: 'POST', body });
      } catch (err) {
        toast(err.message, 'error', 7000);
      }
      return;
    }
    if (action === 'remove') {
      try {
        await api(`/api/downloads/${button.dataset.id}`, { method: 'DELETE' });
      } catch (err) {
        toast(err.message, 'error');
      }
    }
  }

  /* ------------------------------- история ----------------------------- */

  async function openHistory() {
    openModal('modal-history');
    await loadHistory();
  }

  async function loadHistory() {
    if (state.historyLoading) return;
    state.historyLoading = true;
    const list = $('#history-list');
    if (list && !state.historyItems.length) {
      list.innerHTML = '<div class="history-empty">Загружаем историю…</div>';
    }
    try {
      const res = await api('/api/history');
      state.historyItems = Array.isArray(res.items) ? res.items : [];
      renderHistory();
    } catch (err) {
      if (list) {
        list.innerHTML = `<div class="history-empty error">${esc(err.message)}</div>`;
      }
    } finally {
      state.historyLoading = false;
    }
  }

  function historyFiltered() {
    const query = ($('#history-search') ? $('#history-search').value : '').trim().toLowerCase();
    const source = $('#history-source') ? $('#history-source').value : '';
    const status = $('#history-status') ? $('#history-status').value : '';
    const sort = $('#history-sort') ? $('#history-sort').value : 'new';
    let items = state.historyItems.slice();
    if (query) {
      items = items.filter((item) =>
        [item.title, item.artist, item.playlistTitle, item.file]
          .filter(Boolean)
          .some((value) => String(value).toLowerCase().includes(query))
      );
    }
    if (source) items = items.filter((item) => (item.source || 'soundcloud') === source);
    if (status) items = items.filter((item) => (item.status || 'done') === status);
    if (sort === 'old') {
      items.sort((a, b) => (a.finishedAt || 0) - (b.finishedAt || 0));
    } else if (sort === 'title') {
      items.sort((a, b) => String(a.title || '').localeCompare(String(b.title || ''), 'ru'));
    } else {
      items.sort((a, b) => (b.finishedAt || 0) - (a.finishedAt || 0));
    }
    return items;
  }

  function renderHistory() {
    const list = $('#history-list');
    if (!list) return;
    const items = historyFiltered();
    if (!items.length) {
      list.innerHTML = `<div class="history-empty">${
        state.historyItems.length ? 'Ничего не найдено.' : 'История пока пуста.'
      }</div>`;
      return;
    }
    list.innerHTML = items
      .map((item) => {
        const status = item.status || 'done';
        const file = item.file || '';
        const subtitle = [
          item.artist ? esc(item.artist) : '',
          item.playlistTitle ? esc(item.playlistTitle) : '',
          SOURCE_LABELS[item.source] || esc(item.source || ''),
          fmtDate(item.finishedAt),
          item.fileSize ? fmtBytes(item.fileSize) : '',
        ]
          .filter(Boolean)
          .join(' · ');
        return `
        <div class="history-item">
          <div class="history-main">
            <div class="history-title" title="${esc(item.title)}">${esc(item.title || 'Без названия')}</div>
            <div class="history-sub">${subtitle}</div>
            <div class="history-meta">
              <span class="status-pill status-${esc(status)}">${esc(STATUS_LABELS[status] || status)}</span>
              ${item.error ? `<span class="history-error" title="${esc(item.error)}">${esc(item.error)}</span>` : ''}
            </div>
          </div>
          <div class="history-actions">
            <button class="icon-btn" data-hact="retry" data-id="${esc(item.id)}" title="Повторить загрузку">${ICON.retry}</button>
            <button class="icon-btn" data-hact="open" data-dir="${esc(item.dir || '')}" data-file="${esc(file)}" title="Открыть файл в папке">${ICON.folder}</button>
            <button class="icon-btn danger" data-hact="delete-file" data-id="${esc(item.id)}" data-title="${esc(item.title)}" title="Удалить файл с диска">${ICON.close}</button>
            <button class="icon-btn" data-hact="forget" data-id="${esc(item.id)}" title="Удалить только запись (файл останется)">${ICON.trash || ICON.close}</button>
          </div>
        </div>`;
      })
      .join('');
  }

  async function handleHistoryAction(button) {
    const action = button.dataset.hact;
    const id = button.dataset.id;
    if (action === 'open') {
      try {
        const body = {};
        if (button.dataset.dir) body.path = button.dataset.dir;
        if (button.dataset.file) body.file = button.dataset.file;
        await api('/api/open-folder', { method: 'POST', body });
      } catch (err) {
        toast(err.message, 'error', 7000);
      }
      return;
    }
    if (action === 'retry') {
      try {
        await api(`/api/history/${id}/retry`, { method: 'POST' });
        toast('Загрузка добавлена в очередь', 'success');
        closeModal('modal-history');
        openDrawer();
      } catch (err) {
        toast(err.message, 'error', 7000);
      }
      return;
    }
    if (action === 'forget') {
      if (!confirm('Удалить запись из истории? Музыкальный файл останется на диске.')) return;
      try {
        await api(`/api/history/${id}`, { method: 'DELETE' });
        state.historyItems = state.historyItems.filter((item) => item.id !== id);
        renderHistory();
        toast('Запись удалена, файл остался');
      } catch (err) {
        toast(err.message, 'error');
      }
      return;
    }
    if (action === 'delete-file') {
      const title = button.dataset.title || 'этот трек';
      if (
        !confirm(
          `Удалить файл «${title}» с диска?\n\nЭто необратимо. Запись истории тоже будет удалена.`
        )
      ) {
        return;
      }
      try {
        await api(`/api/history/${id}/file`, { method: 'DELETE' });
        state.historyItems = state.historyItems.filter((item) => item.id !== id);
        renderHistory();
        toast('Файл удалён', 'success');
      } catch (err) {
        toast(err.message, 'error');
      }
    }
  }

  /* ---------------------------- обновления ----------------------------- */

  async function checkAppUpdate(showResult = false) {
    try {
      const info = await api('/api/update/check');
      state.updateInfo = info;
      if (info && info.ok && info.available) {
        const banner = $('#update-banner');
        const title = $('#update-title');
        const notes = $('#update-notes');
        if (title) title.textContent = `Доступна версия ${info.latest}`;
        if (notes) {
          const text = String(info.notes || '').split('\n').filter(Boolean).slice(0, 2).join(' ');
          notes.textContent = text ? `— ${text}` : '';
        }
        if (banner) banner.hidden = false;
        if (showResult) toast(`Доступна новая версия ${info.latest}`, 'info', 6000);
      } else if (showResult && info && info.error) {
        toast(info.error, 'info', 6000);
      }
    } catch (err) {
      if (showResult) toast(err.message, 'error', 6000);
    }
  }

  async function installUpdate() {
    if (state.updateBusy) return;
    const button = $('#btn-update-now');
    state.updateBusy = true;
    if (button) {
      button.disabled = true;
      button.textContent = 'Скачиваем…';
    }
    try {
      const info = state.updateInfo || {};
      const res = await api('/api/update/download', { method: 'POST' });
      const version = res.version || info.latest || '';
      toast(`Обновление ${version} скачано и проверено`, 'success', 6000);
      const restart = confirm(
        'Обновление скачано и проверено. Установить сейчас?\n\n' +
          'Приложение закроется, заменит свои файлы и запустится снова.\n' +
          'Настройки, история и скачанная музыка (папки data и downloads) не затрагиваются.'
      );
      if (restart) {
        await api('/api/update/install', { method: 'POST' });
        toast('Приложение перезапускается для установки обновления…', 'info', 8000);
      } else {
        toast('Обновление скачано. Установить его можно позже в настройках.', 'info', 6000);
      }
      const banner = $('#update-banner');
      if (banner && restart) banner.hidden = true;
    } catch (err) {
      toast(err.message, 'error', 9000);
    } finally {
      state.updateBusy = false;
      if (button) {
        button.disabled = false;
        button.textContent = 'Обновить';
      }
    }
  }

  /* ----------------------------- компоненты ---------------------------- */

  async function loadComponents() {
    try {
      const info = await api('/api/components');
      renderComponents(info);
    } catch {
      /* компоненты не критичны для работы */
    }
  }

  function renderComponents(info) {
    state.components = info || {};
    const ytdlp = $('#cmp-ytdlp');
    const ffmpeg = $('#cmp-ffmpeg');
    if (ytdlp) {
      ytdlp.textContent = info.ytdlp
        ? `${info.ytdlp}${info.latestYtdlp && info.latestYtdlp !== info.ytdlp ? ` → ${info.latestYtdlp}` : ''}`
        : 'не найден';
    }
    if (ffmpeg) {
      ffmpeg.textContent = info.ffmpeg
        ? `${info.ffmpeg}${info.latestFfmpeg && info.latestFfmpeg !== info.ffmpeg ? ` → ${info.latestFfmpeg}` : ''}`
        : 'не найден';
    }
    const checked = $('#cmp-checked');
    if (checked) {
      checked.textContent = info.checkedAt
        ? `Последняя проверка: ${fmtDate(info.checkedAt)}`
        : 'Последняя проверка: —';
    }
  }

  async function checkComponents() {
    const button = $('#btn-components-check');
    if (button) {
      button.disabled = true;
      button.textContent = 'Проверяем…';
    }
    try {
      const info = await api('/api/components/check', { method: 'POST' });
      renderComponents(info);
      if (info.error) {
        toast(info.error, 'info', 6000);
      } else if (info.ytdlpAvailable || info.ffmpegAvailable) {
        toast('Есть обновления компонентов', 'info');
      } else {
        toast('Компоненты актуальны', 'success');
      }
    } catch (err) {
      toast(err.message, 'error', 6000);
    } finally {
      if (button) {
        button.disabled = false;
        button.innerHTML =
          '<svg class="icon"><use href="#i-refresh" /></svg> Проверить обновления';
      }
    }
  }

  async function componentAction(action, component) {
    const name = component === 'ffmpeg' ? 'FFmpeg' : 'yt-dlp';
    if (action === 'rollback') {
      if (!confirm(`Откатить ${name} к предыдущей версии из резервной копии?`)) return;
    }
    const endpoint = action === 'rollback' ? '/api/components/rollback' : '/api/components/update';
    try {
      toast(`${action === 'rollback' ? 'Откатываем' : 'Обновляем'} ${name}…`, 'info', 4000);
      const res = await api(endpoint, { method: 'POST', body: { component } });
      toast(`${name}: ${res.current || 'готово'}`, 'success', 6000);
      await loadComponents();
    } catch (err) {
      toast(err.message, 'error', 9000);
    }
  }

  /* ---------------------------- диагностика ---------------------------- */

  async function copyDiagnostics() {
    const button = $('#btn-copy-diag');
    if (button) button.disabled = true;
    try {
      const res = await api('/api/diagnostics');
      const text = String(res.text || '');
      let copied = false;
      try {
        await navigator.clipboard.writeText(text);
        copied = true;
      } catch {
        const area = document.createElement('textarea');
        area.value = text;
        area.style.position = 'fixed';
        area.style.opacity = '0';
        document.body.appendChild(area);
        area.select();
        try {
          copied = document.execCommand('copy');
        } catch {
          copied = false;
        }
        area.remove();
      }
      toast(
        copied ? 'Диагностика скопирована в буфер обмена' : 'Не удалось скопировать автоматически',
        copied ? 'success' : 'error'
      );
    } catch (err) {
      toast(err.message, 'error');
    } finally {
      if (button) button.disabled = false;
    }
  }

  function applyMyView(resource, res) {
    const user = state.auth.user;
    state.selected.clear();
    state.view = {
      kind: 'user',
      source: 'soundcloud',
      title: user ? user.username : 'Мои треки',
      subtitle: RESOURCE_LABELS[resource] || null,
      artwork: user ? user.avatar : null,
      artworkFull: user ? user.avatar : null,
      entries: res.entries,
      next: res.next,
      more: userMoreUrl('soundcloud', user, resource),
      user,
      resource,
    };
  }

  /* --------------------------------- старт ----------------------------- */

  const SPLASH_MIN_MS = 180; /* Rust-бэкенд уже запущен: заставка нужна лишь чтобы не мигал пустой экран */
  const bootStartedAt = Date.now();

  function finishSplash() {
    const splash = $('#splash');
    const wait = Math.max(0, SPLASH_MIN_MS - (Date.now() - bootStartedAt));
    setTimeout(() => {
      document.body.classList.remove('is-booting');
      document.body.classList.add('ready');
      if (splash) splash.classList.add('hidden');
      setTimeout(() => {
        if (splash && splash.parentNode) splash.parentNode.removeChild(splash);
      }, 700);
    }, wait);
  }

  async function checkHealth() {
    try {
      const health = await api('/api/health');
      const version = $('#diag-version');
      if (version) version.textContent = health.version || '—';
      if (!health.python || !health.ffmpeg) {
        toast('Не найдены встроенные компоненты (Python/FFmpeg). Переустановите папку приложения.', 'error', 9000);
      }
    } catch {
      /* игнорируем */
    }
  }

  async function boot() {
    bindEvents();
    setSourceTab('soundcloud', false);
    renderAuth();
    renderQuick();
    renderContent();
    connectSSE();
    try {
      const [settingsRes, authRes, spotifyRes] = await Promise.all([
        api('/api/settings'),
        api('/api/auth/status'),
        api('/api/spotify/status').catch(() => ({ connected: false, user: null })),
      ]);
      state.settings = settingsRes.settings;
      state.auth = authRes;
      state.spotify =
        spotifyRes && spotifyRes.connected
          ? { connected: true, user: spotifyRes.user }
          : { connected: false, user: null };
      state.youtubeProfileUrl = settingsRes.settings.youtubeProfileUrl || null;
      state.spotifyProfileUrl =
        settingsRes.settings.spotifyProfileUrl || (state.spotify.user && state.spotify.user.url) || null;
      applySettingsToForm();
      renderAuth();
      renderQuick();
      renderSpotifyConnected();
    } catch (err) {
      toast(err.message, 'error');
    }
    finishSplash();
    checkHealth();
    // Проверка обновления не блокирует запуск и молча пропускается без сети.
    setTimeout(() => checkAppUpdate(false), 1500);
  }

  document.addEventListener('DOMContentLoaded', boot);
})();

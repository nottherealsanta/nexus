(() => {
  const data = window.OPTIONS;
  if (!data) {
    document.body.innerHTML = '<main class="shell"><p class="empty">Options data is missing. Run <code>sh options/build.sh</code> from the video folder.</p></main>';
    return;
  }

  const musicGrid = document.querySelector('#music-grid');
  const voiceGrid = document.querySelector('#voice-grid');
  const styleGrid = document.querySelector('#style-grid');
  const audioFiles = new Set(data.audio_files || []);

  const formatTime = (seconds) => {
    const total = Math.round(seconds || 0);
    const mins = Math.floor(total / 60);
    const secs = String(total % 60).padStart(2, '0');
    return `${mins}:${secs}`;
  };
  const makeAudio = (src, label) => {
    const audio = document.createElement('audio');
    audio.controls = true;
    audio.preload = 'metadata';
    audio.setAttribute('aria-label', label);
    audio.src = src;
    audio.addEventListener('error', () => {
      audio.title = `Could not load ${src}`;
    });
    return audio;
  };

  const musicEntries = Object.entries(data.music || {});
  document.querySelector('#music-count').textContent = `${musicEntries.length} options`;
  for (const [key, music] of musicEntries) {
    const card = document.createElement('article');
    card.className = 'card';
    const title = document.createElement('div');
    title.className = 'card-top';
    title.innerHTML = `<h3>Option ${key.toUpperCase()}</h3>${key === data.current.music ? '<span class="badge">Current</span>' : '<span class="count">MUSIC</span>'}`;
    card.append(title);
    const path = `../audio/${music.path}`;
    card.append(makeAudio(path, `Music option ${key}`));
    const metrics = document.createElement('div');
    metrics.className = 'metrics';
    for (const [label, value] of [['BPM', music.bpm], ['Length', formatTime(music.duration)], ['LUFS', music.lufs]]) {
      const metric = document.createElement('span');
      metric.className = 'metric';
      metric.innerHTML = `<b>${label}</b> ${value}`;
      metrics.append(metric);
    }
    const description = document.createElement('p');
    description.className = 'description';
    description.textContent = music.description;
    card.append(metrics, description);
    musicGrid.append(card);
  }

  const voiceEntries = Object.entries(data.voices || {});
  document.querySelector('#voice-count').textContent = `${voiceEntries.length} voices`;
  for (const [name, voice] of voiceEntries) {
    const card = document.createElement('article');
    card.className = 'card voice-card';
    const top = document.createElement('div');
    top.className = 'voice-top';
    top.innerHTML = `<div><h3>${name[0].toUpperCase()}${name.slice(1)}</h3><div class="voice-meta">${formatTime(Object.values(voice.durations).reduce((sum, value) => sum + value, 0))} total · ${voice.lufs_scene01} LUFS · ${voice.over_slot.length ? `over slot ${voice.over_slot.join(', ')}` : 'fits all slots'}</div></div>${name === data.current.voice ? '<span class="badge">Current</span>' : ''}`;
    card.append(top);
    for (const scene of ['01', '04']) {
      const row = document.createElement('div');
      row.className = 'scene';
      const label = document.createElement('span');
      label.className = 'scene-label';
      label.textContent = `Scene ${scene}`;
      const src = `../audio/${voice.dir}${scene}.wav`;
      const player = makeAudio(src, `${name}, scene ${scene}`);
      if (!audioFiles.has(src)) player.title = 'Audio file was not found during build';
      row.append(label, player);
      card.append(row);
    }
    const actions = document.createElement('div');
    actions.className = 'voice-actions';
    const button = document.createElement('button');
    button.type = 'button';
    button.textContent = 'Play all scenes';
    button.setAttribute('aria-label', `Play all scenes for ${name}`);
    const status = document.createElement('span');
    status.className = 'voice-status';
    status.setAttribute('aria-live', 'polite');
    const sequence = new Audio();
    sequence.preload = 'none';
    let playing = false;
    let sceneIndex = 0;
    const stop = () => {
      playing = false;
      sequence.pause();
      sequence.onended = null;
      button.textContent = 'Play all scenes';
      status.textContent = '';
    };
    button.addEventListener('click', async () => {
      if (playing) {
        stop();
        return;
      }
      document.querySelectorAll('audio').forEach((audio) => audio.pause());
      playing = true;
      sceneIndex = 0;
      button.textContent = 'Stop scenes';
      const playNext = async () => {
        if (!playing || sceneIndex >= 10) {
          stop();
          status.textContent = 'All scenes finished';
          return;
        }
        const scene = String(sceneIndex + 1).padStart(2, '0');
        status.textContent = `Playing scene ${scene} of 10`;
        sequence.src = `../audio/${voice.dir}${scene}.wav`;
        sequence.onended = () => { sceneIndex += 1; playNext(); };
        try {
          await sequence.play();
        } catch {
          status.textContent = `Could not play scene ${scene}`;
          stop();
        }
      };
      await playNext();
    });
    actions.append(button, status);
    const notes = document.createElement('p');
    notes.className = 'voice-notes';
    notes.textContent = voice.description;
    card.append(actions, notes);
    voiceGrid.append(card);
  }

  // Browsers without H.264 (some Chromium builds) get the VP9 WebM copy next to each MP4.
  const h264 = document.createElement('video').canPlayType('video/mp4; codecs="avc1.640028"') !== '';
  const playable = (src) => (h264 ? src : src.replace(/\.mp4$/i, '.webm'));

  const films = data.films || [];
  document.querySelector('#film-count').textContent = `${films.length} of 10 films`;
  const filmGrid = document.querySelector('#film-grid');
  for (const src of films) {
    const name = src.split('/').pop().replace(/\.mp4$/i, '');
    const [nn, style, music, voice] = name.split('_');
    const card = document.createElement('article');
    card.className = 'card style-card';
    const video = document.createElement('video');
    video.controls = true;
    video.playsInline = true;
    video.preload = 'metadata';
    video.src = playable(src);
    video.setAttribute('aria-label', `Film ${nn}`);
    const title = document.createElement('div');
    title.className = 'style-title';
    title.innerHTML = `<h3>${nn} · style ${style}</h3><span>music ${music} · ${voice}</span>`;
    card.append(video, title);
    filmGrid.append(card);
  }

  const styles = data.styles || [];
  document.querySelector('#style-count').textContent = `${styles.length} ${styles.length === 1 ? 'style' : 'styles'}`;
  const styleSelect = document.querySelector('#mix-style');
  const mixVideo = document.querySelector('#mix-video');
  const mixEmpty = document.querySelector('#mix-empty');
  if (styles.length) {
    for (const src of styles) {
      const filename = src.split('/').pop();
      const id = filename.replace(/^style_/, '').replace(/\.mp4$/i, '');
      const card = document.createElement('article');
      card.className = 'card style-card';
      const video = document.createElement('video');
      video.controls = true;
      video.muted = true;
      video.loop = true;
      video.playsInline = true;
      video.preload = 'metadata';
      video.src = playable(src);
      video.setAttribute('aria-label', `Style ${id} video preview`);
      const title = document.createElement('div');
      title.className = 'style-title';
      title.innerHTML = `<h3>Style ${id}</h3><span>Muted · loop</span>`;
      card.append(video, title);
      styleGrid.append(card);
      const option = document.createElement('option');
      option.value = src;
      option.textContent = `Style ${id}`;
      styleSelect.append(option);
    }
    mixVideo.src = playable(styles[0]);
    mixEmpty.textContent = `Previewing ${styles[0].split('/').pop().replace(/\.mp4$/i, '')}`;
  } else {
    const empty = document.createElement('div');
    empty.className = 'empty';
    empty.textContent = 'No style_*.mp4 renders yet. Add a style render, then run options/build.sh to refresh this page.';
    styleGrid.append(empty);
    const option = document.createElement('option');
    option.value = '';
    option.textContent = 'No styles available';
    styleSelect.append(option);
    styleSelect.disabled = true;
    mixEmpty.textContent = 'A style preview will appear here when renders are available.';
  }

  const musicSelect = document.querySelector('#mix-music');
  for (const [key, music] of musicEntries) {
    const option = document.createElement('option');
    option.value = `../audio/${music.path}`;
    option.textContent = `Option ${key.toUpperCase()}${key === data.current.music ? ' · current' : ''}`;
    if (key === data.current.music) option.selected = true;
    musicSelect.append(option);
  }
  const voiceSelect = document.querySelector('#mix-voice');
  for (const [name, voice] of voiceEntries) {
    const option = document.createElement('option');
    option.value = `../audio/${voice.dir}02.wav`;
    option.textContent = `${name[0].toUpperCase()}${name.slice(1)}${name === data.current.voice ? ' · current' : ''}`;
    if (name === data.current.voice) option.selected = true;
    voiceSelect.append(option);
  }

  styleSelect.addEventListener('change', () => {
    if (!styleSelect.value) return;
    mixVideo.src = playable(styleSelect.value);
    mixVideo.load();
    mixEmpty.textContent = `Previewing ${styleSelect.value.split('/').pop().replace(/\.mp4$/i, '')}`;
  });
  let mixAudio;
  let voiceAudio;
  const mixStatus = document.querySelector('#mix-status');
  document.querySelector('#mix-play').addEventListener('click', async () => {
    mixVideo.pause();
    if (mixAudio) { mixAudio.pause(); mixAudio = null; }
    if (voiceAudio) { voiceAudio.pause(); voiceAudio = null; }
    if (!styleSelect.value) {
      mixStatus.textContent = 'No style video is available yet.';
      return;
    }
    document.querySelectorAll('audio').forEach((audio) => audio.pause());
    mixAudio = new Audio(musicSelect.value);
    mixAudio.volume = 0.4;
    voiceAudio = new Audio(voiceSelect.value);
    try {
      await Promise.all([mixVideo.play(), mixAudio.play(), voiceAudio.play()]);
      mixStatus.textContent = 'Playing picture + music + scene 02';
    } catch (error) {
      mixStatus.textContent = 'Could not start one or more tracks. Check the selected files.';
      mixVideo.pause();
      if (mixAudio) mixAudio.pause();
      if (voiceAudio) voiceAudio.pause();
      console.warn('Mix preview playback failed', error);
    }
  });
})();

use super::*;

/// Opens the Screenshots recording `movie`, with the `words` said over it,
/// to trim, in place of anything open. Safe from any thread; reads its
/// frames on its own.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn open_recording(movie: PathBuf, words: Vec<clip::Word>) {
    open_movie(movie, words, None, clip::shared_presented(None));
}

pub(super) fn open_movie(
    movie: PathBuf,
    words: Vec<clip::Word>,
    guard: Option<Arc<dyn Send + Sync>>,
    presented: clip::Presented,
) {
    let Some(editor) = EDITOR.get().cloned() else {
        clip::finish_presented(
            &presented,
            Err("the screenshot editor is unavailable".into()),
        );
        return;
    };
    if editor.window.is_closed() {
        clip::finish_presented(&presented, Err("the screenshot editor is closed".into()));
        return;
    }
    let app = editor.app;
    let images = editor.images;
    let worker_presented = Arc::clone(&presented);
    let spawned = std::thread::Builder::new()
        .name("hex-recording-editor".into())
        .spawn(move || {
            let Ok(clip) = Clip::decode_with_guard(guard, || {
                clip::load_with_cache(movie, words, Some(images.as_ref()))
            }) else {
                tracing::warn!("could not open the recording");
                clip::finish_presented(
                    &worker_presented,
                    Err("could not open the recording".into()),
                );
                return;
            };
            let screen = export::screen_under_pointer();
            let ui_presented = Arc::clone(&worker_presented);
            app.update(move |s, tx| {
                // Dictation stays dictation: nothing talks over a recording.
                *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
                s.load_clip(clip, screen);
                s.attach_player();
                s.show_window();
                clip::finish_presented(&ui_presented, Ok(()));
                tx.animated();
                tx.wake_after(Duration::ZERO);
            });
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not open the recording editor");
        clip::finish_presented(
            &presented,
            Err("could not start the recording editor".into()),
        );
    }
}

/// Opens a recording card immediately using its in-memory first frame so the
/// zoom flight starts with zero probe/filmstrip wait, then upgrades the
/// filmstrip and high-res poster in place once `clip::load_with_cache` finishes.
pub(crate) fn open_recording_from_card(
    movie: PathBuf,
    duration_ms: u64,
    words: Vec<clip::Word>,
    preview: CardPreview,
    from: From,
    guard: Option<Arc<dyn Send + Sync>>,
) {
    let Some(editor) = EDITOR.get().cloned() else {
        zoom::unopened(Some(from));
        return;
    };
    if editor.window.is_closed() {
        zoom::unopened(Some(from));
        return;
    }
    let app = editor.app;
    let images = editor.images;
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    let preview_shot = Shot {
        image: preview.image.clone(),
        rgba: Arc::new(Vec::new()),
        size: preview.size,
        scale: preview.scale,
    };
    let mut initial_clip = Clip::new(
        movie.clone(),
        duration_ms.max(1),
        vec![(
            0,
            Shot {
                image: preview.image,
                rgba: Arc::new(Vec::new()),
                size: preview.size,
                scale: preview.scale,
            },
        )],
        words.clone(),
    );
    initial_clip.guard = guard.clone();
    initial_clip.poster = Some(preview_shot);
    initial_clip.pixels = preview.size;
    app.update(move |s, tx| {
        *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        s.load_clip(initial_clip, preview.screen);
        s.display_id = preview.display_id;
        s.generation = generation;
        s.zoom = Some(zoom::Zoom::new(from));
        s.attach_player();
        s.show_window();
        tx.animated();
        tx.wake_after(Duration::ZERO);
    });
    let bg_app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("hex-recording-editor".into())
        .spawn(move || {
            let Ok(loaded) = Clip::decode_with_guard(guard, || {
                clip::load_with_cache(movie, words, Some(images.as_ref()))
            }) else {
                tracing::warn!("could not load recording filmstrip");
                return;
            };
            bg_app.update(move |s, tx| {
                if !s.on || s.generation != generation {
                    return;
                }
                if let Some(existing) = &mut s.clip {
                    existing.upgrade(loaded);
                    tx.wake_after(Duration::ZERO);
                }
            });
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not spawn recording filmstrip loader");
    }
}

/// Opens the shot at `path` in the editor with `words` already said over
/// it, in place of anything open. Safe from any thread; reads the file on
/// its own.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn open_with(path: PathBuf, words: String) {
    let images = EDITOR.get().map(|editor| editor.images.clone());
    let spawned = std::thread::Builder::new()
        .name("hex-screenshot-editor".into())
        .spawn(move || {
            let decoded = std::fs::read(&path)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| export::decode_bytes_with_cache(&bytes, images.as_deref()))
                .and_then(|shot| present_still(shot, Some(path), words));
            if decoded.is_err() {
                tracing::warn!("could not open the screenshot");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not open the screenshot editor");
    }
}

/// Opens a screenshot card immediately using its in-memory preview image so
/// the zoom flight starts on the next frame with zero PNG decode wait, then
/// swaps in the full-resolution decoded PNG in place.
pub(crate) fn open_from_card(path: PathBuf, preview: CardPreview, from: From) {
    let Some(editor) = EDITOR.get().cloned() else {
        zoom::unopened(Some(from));
        return;
    };
    if editor.window.is_closed() {
        zoom::unopened(Some(from));
        return;
    }
    let app = editor.app;
    let images = editor.images;
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    let preview_shot = Shot {
        image: preview.image,
        rgba: Arc::new(Vec::new()),
        size: preview.size,
        scale: preview.scale,
    };
    let file_for_ui = path.clone();
    app.update(move |s, tx| {
        s.load(preview_shot, preview.screen);
        s.display_id = preview.display_id;
        s.zoom = Some(zoom::Zoom::new(from));
        s.file = Some(file_for_ui.clone());
        s.words.clear();
        s.listen = Listen::Idle;
        s.waiting = None;
        s.generation = generation;
        *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, file_for_ui));
        s.show_window();
        tx.animated();
        tx.wake_after(Duration::ZERO);
    });
    let bg_app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("hex-screenshot-editor".into())
        .spawn(move || {
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    tracing::warn!(%error, path = %path.display(), "could not read full screenshot");
                    return;
                }
            };
            let shot = match export::decode_bytes_with_cache(&bytes, Some(images.as_ref())) {
                Ok(shot) => shot,
                Err(error) => {
                    tracing::warn!(%error, path = %path.display(), "could not decode full screenshot");
                    return;
                }
            };
            bg_app.update(move |s, tx| {
                if !s.on || s.generation != generation {
                    return;
                }
                s.stage_shot(shot);
                tx.wake_after(Duration::ZERO);
            });
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not spawn full screenshot decoder");
    }
}

/// Open a finalized PNG or JPEG from delivery or private history. Call on a
/// worker: decode finishes before return, so the caller can release its lease.
/// No card, file path, or dictation target is required.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn open_markup(bytes: &[u8]) -> anyhow::Result<()> {
    let images = EDITOR.get().map(|editor| editor.images.clone());
    present_still(
        export::decode_bytes_with_cache(bytes, images.as_deref())?,
        None,
        String::new(),
    )
}

fn present_still(shot: Shot, file: Option<PathBuf>, words: String) -> anyhow::Result<()> {
    let editor = EDITOR
        .get()
        .ok_or_else(|| anyhow::anyhow!("screenshot editor unavailable"))?;
    let app = editor.app.clone();
    let screen = export::screen_under_pointer();
    app.update(move |s, tx| {
        s.load(shot, screen);
        s.generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        s.file = file;
        s.words = words;
        *OPEN.lock().unwrap_or_else(|e| e.into_inner()) =
            s.file.clone().map(|path| (s.generation, path));
        s.show_window();
        tx.animated();
        tx.wake_after(Duration::ZERO);
    });
    Ok(())
}

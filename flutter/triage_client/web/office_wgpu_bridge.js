(function () {
  if (window.__triageOfficeWgpu) return;

  let modulePromise = null;
  let nextId = 1;
  const instances = new Map();

  function loadModule() {
    if (!modulePromise) {
      modulePromise = import('./office_wgpu/triage_office_wgpu.js')
        .then(async (mod) => {
          await mod.default();
          return mod;
        })
        .catch((err) => {
          modulePromise = null;
          throw err;
        });
    }
    return modulePromise;
  }

  function startLoop(entry) {
    if (entry.disposed || entry.rafId !== null) return;
    entry.lastTs = 0;

    const tick = (ts) => {
      entry.rafId = null;
      if (entry.disposed || entry.lost) return;
      if (entry.paused || document.hidden || !entry.canvas.isConnected) {
        entry.lastTs = 0;
        if (!entry.paused && !document.hidden) {
          entry.rafId = requestAnimationFrame(tick);
        }
        return;
      }

      const dt = entry.lastTs > 0 ? Math.min(0.1, Math.max(0, (ts - entry.lastTs) / 1000)) : 0.016;
      entry.lastTs = ts;

      try {
        const labels = entry.renderer.step_and_render(dt);
        if (typeof labels === 'string' && labels !== entry.lastLabels) {
          entry.lastLabels = labels;
          entry.onLabels(entry.width, entry.height, labels);
        }
      } catch (err) {
        console.error('office-wgpu web render error:', err);
        markLost(entry);
        return;
      }

      entry.rafId = requestAnimationFrame(tick);
    };

    entry.rafId = requestAnimationFrame(tick);
  }

  function stopLoop(entry) {
    if (entry.rafId !== null) {
      cancelAnimationFrame(entry.rafId);
      entry.rafId = null;
    }
  }

  function markLost(entry) {
    if (entry.lost || entry.disposed) return;
    entry.lost = true;
    stopLoop(entry);
    try {
      entry.onLost();
    } catch (_) {
      // Ignore callback errors during teardown.
    }
  }

  async function create(canvas, width, height, onLabels, onLost) {
    const mod = await loadModule();
    const renderer = await mod.WebOfficeRenderer.create(canvas, width, height);
    const id = nextId++;
    const entry = {
      id,
      canvas,
      renderer,
      width: renderer.width(),
      height: renderer.height(),
      paused: false,
      disposed: false,
      lost: false,
      rafId: null,
      lastTs: 0,
      lastLabels: '',
      onLabels: typeof onLabels === 'function' ? onLabels : function () {},
      onLost: typeof onLost === 'function' ? onLost : function () {},
      onContextLost: null,
      onVisibilityChange: null,
    };

    entry.onContextLost = (event) => {
      event.preventDefault();
      markLost(entry);
    };
    entry.onVisibilityChange = () => {
      if (entry.disposed || entry.lost) return;
      if (document.hidden || entry.paused) {
        stopLoop(entry);
      } else {
        startLoop(entry);
      }
    };

    canvas.addEventListener('webglcontextlost', entry.onContextLost, false);
    document.addEventListener('visibilitychange', entry.onVisibilityChange, false);

    instances.set(id, entry);
    startLoop(entry);
    return {
      id,
      backend: renderer.backend_name(),
      width: entry.width,
      height: entry.height,
    };
  }

  function get(id) {
    const entry = instances.get(id);
    if (!entry || entry.disposed || entry.lost) return null;
    return entry;
  }

  window.__triageOfficeWgpu = {
    create,
    resize(id, width, height) {
      const entry = get(id);
      if (!entry) return;
      entry.renderer.resize(width, height);
      entry.width = entry.renderer.width();
      entry.height = entry.renderer.height();
    },
    updateState(id, json) {
      const entry = get(id);
      if (!entry) return;
      entry.renderer.update_state(json);
    },
    orbit(id, dx, dy) {
      const entry = get(id);
      if (!entry) return;
      entry.renderer.orbit(dx, dy);
    },
    zoom(id, delta) {
      const entry = get(id);
      if (!entry) return;
      entry.renderer.zoom(delta);
    },
    resetCamera(id) {
      const entry = get(id);
      if (!entry) return;
      entry.renderer.reset_camera();
    },
    focusTarget(id, targetId) {
      const entry = get(id);
      if (!entry) return;
      entry.renderer.focus_target(targetId);
    },
    hitTest(id, x, y, vw, vh) {
      const entry = get(id);
      if (!entry) return null;
      const hit = entry.renderer.hit_test(x, y, vw, vh);
      return hit == null ? null : hit;
    },
    setHover(id, x, y, vw, vh) {
      const entry = get(id);
      if (!entry) return null;
      const hit = entry.renderer.set_hover(x, y, vw, vh);
      return hit == null ? null : hit;
    },
    clearHover(id) {
      const entry = get(id);
      if (!entry) return;
      entry.renderer.clear_hover();
    },
    setPaused(id, paused) {
      const entry = get(id);
      if (!entry) return;
      entry.paused = !!paused;
      if (entry.paused || document.hidden) {
        stopLoop(entry);
      } else {
        startLoop(entry);
      }
    },
    latestLabels(id) {
      const entry = get(id);
      if (!entry) return null;
      return {
        width: entry.width,
        height: entry.height,
        labels: entry.renderer.latest_labels(),
      };
    },
    dispose(id) {
      const entry = instances.get(id);
      if (!entry || entry.disposed) return;
      entry.disposed = true;
      instances.delete(id);
      stopLoop(entry);
      entry.canvas.removeEventListener('webglcontextlost', entry.onContextLost, false);
      document.removeEventListener('visibilitychange', entry.onVisibilityChange, false);
      try {
        entry.renderer.dispose();
        entry.renderer.free();
      } catch (_) {
        // Ignore teardown errors if the context was already dropped.
      }
    },
  };
})();

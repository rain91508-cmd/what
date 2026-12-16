import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import './index.css'

// Import kdbStorage to expose it to global scope for WASM
import './core/storage/kdbStorage'

// i18n
import { I18nProvider } from './i18n'

// Local wave service worker: serves /api/wave/<name>/* from OPFS
// for waves the user marked "Serve locally" (see wave-sw.js).
if ('serviceWorker' in navigator) {
  window.addEventListener('load', () => {
    navigator.serviceWorker
      .register(`${import.meta.env.BASE_URL}wave-sw.js`, {
        // Never serve the worker script itself from HTTP cache, so
        // header-fallback fixes reach existing installs promptly.
        updateViaCache: 'none',
      })
      .then(async (registration) => {
        // Isolation is decided when the document is created. If
        // this page loaded non-isolated (stale cached document or
        // stripped COOP/COEP) but the worker can re-assert the
        // headers, reload exactly once under its control. The
        // sessionStorage guard prevents a loop on platforms that
        // deny isolation outright (Android WebView).
        if (window.crossOriginIsolated) return
        if (sessionStorage.getItem('what-coi-reloaded')) return
        const worker =
          registration.active || registration.waiting || registration.installing
        if (!worker) return
        if (navigator.serviceWorker.controller) {
          sessionStorage.setItem('what-coi-reloaded', '1')
          window.location.reload()
          return
        }
        navigator.serviceWorker.addEventListener(
          'controllerchange',
          () => {
            if (window.crossOriginIsolated) return
            if (sessionStorage.getItem('what-coi-reloaded')) return
            sessionStorage.setItem('what-coi-reloaded', '1')
            window.location.reload()
          },
          { once: true },
        )
      })
      .catch((err) => console.warn('[LocalWave] service worker registration failed:', err))
  })
}

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <I18nProvider>
      <App />
    </I18nProvider>
  </React.StrictMode>,
)

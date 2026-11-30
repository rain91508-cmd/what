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
      .register(`${import.meta.env.BASE_URL}wave-sw.js`)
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

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { I18nProvider } from "./lib/i18n";
import { detectKeyboardLayout } from "./lib/keyboardLayout";
import { hasBoolPref, PREF_MATCH_LOCAL_LAYOUT, writeBoolPref } from "./lib/prefs";
import "./styles/index.css";

// Start the one layout detection for this window before the first session can
// ask for the preference. Persisting the detected default once (only when the
// person has never chosen) makes every window agree and lets an open session
// pick the value up through the preference-change event. Unknown/failed
// detection keeps the old conservative default.
void detectKeyboardLayout().then((matchLocal) => {
  if (!hasBoolPref(PREF_MATCH_LOCAL_LAYOUT)) {
    writeBoolPref(PREF_MATCH_LOCAL_LAYOUT, matchLocal);
  }
});

const rootEl = document.getElementById("root");
if (!rootEl) throw new Error("#root missing");

createRoot(rootEl).render(
  <StrictMode>
    <I18nProvider>
      <App />
    </I18nProvider>
  </StrictMode>,
);

import { useSyncExternalStore } from "react";

export function isLocalOffline(): boolean {
  return typeof navigator !== "undefined" && navigator.onLine === false;
}

function subscribe(change: () => void): () => void {
  window.addEventListener("offline", change);
  window.addEventListener("online", change);
  return () => {
    window.removeEventListener("offline", change);
    window.removeEventListener("online", change);
  };
}

export function useLocalOffline(): boolean {
  return useSyncExternalStore(subscribe, isLocalOffline);
}

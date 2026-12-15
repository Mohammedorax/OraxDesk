import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it } from "vitest";
import { blankHostProfile } from "./types";
import { useFavoriteOrder } from "./supportLibrary";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const key = "deskvnc.library.favoriteOrder.v1";
const devices = ["a", "b", "c", "d"].map(id => ({
  ...blankHostProfile(),
  id, favorite: id !== "d", friendlyName: "Test " + id, address: id + ".test",
}));
let order: ReturnType<typeof useFavoriteOrder>;
function Probe() {
  order = useFavoriteOrder(devices);
  return null;
}

afterEach(() => localStorage.removeItem(key));

it("shows each current favorite once, ignoring unknown, duplicate and unstarred IDs", () => {
  localStorage.setItem(key, JSON.stringify({ pinned: ["d", "b", "b"], other: ["old", "c", "b"] }));
  const root = createRoot(document.createElement("div"));
  act(() => root.render(createElement(Probe)));
  expect(order.favorites.map(h => h.id)).toEqual(["b", "c", "a"]);
  expect(order.pinnedCount).toBe(1);
  expect(order.actions("d")).toBeNull();
  act(() => root.unmount());
});

it("keeps pins at the front across remounts and stores only ordered profile IDs", () => {
  localStorage.setItem(key, "invalid");
  let root = createRoot(document.createElement("div"));
  act(() => root.render(createElement(Probe)));
  act(() => order.actions("b")!.toggle());
  act(() => order.actions("c")!.move(-1));
  expect(JSON.parse(localStorage.getItem(key)!)).toEqual({ pinned: ["b"], other: ["c", "a"] });
  act(() => root.unmount());
  root = createRoot(document.createElement("div"));
  act(() => root.render(createElement(Probe)));
  expect(order.favorites.map(h => h.id)).toEqual(["b", "c", "a"]);
  expect(order.actions("b")!.isPinned).toBe(true);
  act(() => order.actions("b")!.toggle());
  expect(order.pinnedCount).toBe(0);
  act(() => root.unmount());
});

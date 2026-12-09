import test from "node:test";
import assert from "node:assert/strict";
import {
  CODE_TO_MAC_KEYCODE,
  IME_SENTINEL,
  mapKeyCode,
  createImeInputController,
} from "../public/web/keymap.js";

function createFakeTextarea() {
  const listeners = new Map();
  return {
    value: "",
    selectionStart: 0,
    selectionEnd: 0,
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      listeners.get(type)?.delete(fn);
    },
    setSelectionRange(start, end) {
      this.selectionStart = start;
      this.selectionEnd = end;
    },
    dispatch(type, event = {}) {
      let prevented = false;
      const ev = {
        ...event,
        preventDefault() {
          prevented = true;
        },
      };
      for (const fn of listeners.get(type) || []) {
        fn(ev);
      }
      return { prevented };
    },
  };
}

function setupController({ active = true } = {}) {
  const el = createFakeTextarea();
  const events = [];
  let nowMs = 1000;
  const ctrl = createImeInputController(el, {
    isActive: () => active,
    onTextCommit: (text) => events.push({ type: "text_commit", text }),
    onKeyTap: (keyCode) => events.push({ type: "key_tap", keyCode }),
    now: () => nowMs,
  });
  return {
    el,
    events,
    ctrl,
    advance(ms) {
      nowMs += ms;
    },
  };
}

test("issue #35: non-composed ASCII input outside composition emits text_commit", () => {
  const { el, events } = setupController();
  el.value = "a";
  el.dispatch("input", { inputType: "insertText", data: "a" });
  assert.deepEqual(events, [{ type: "text_commit", text: "a" }]);
  assert.equal(el.value, IME_SENTINEL);
});

test("Android Chrome: typing 'hello 123' via non-composed input events preserves all characters", () => {
  const { el, events, advance } = setupController();
  el.dispatch("focus");
  assert.equal(el.value, IME_SENTINEL);

  for (const ch of "hello 123") {
    el.value = `${IME_SENTINEL}${ch}`;
    el.dispatch("input", { inputType: "insertText", data: ch });
    advance(15);
  }
  assert.equal(
    events.filter((e) => e.type === "text_commit").map((e) => e.text).join(""),
    "hello 123"
  );
});

test("Android Chrome / iOS Safari: composed CJK text commits once even with trailing input event", () => {
  const { el, events, ctrl, advance } = setupController();
  el.dispatch("focus");
  el.dispatch("compositionstart");
  assert.equal(ctrl.isComposing, true);

  el.value = `${IME_SENTINEL}ni`;
  el.dispatch("input", { inputType: "insertCompositionText", isComposing: true, data: "ni" });
  assert.equal(events.length, 0);

  el.value = `${IME_SENTINEL}你好`;
  el.dispatch("compositionend", { data: "你好" });
  assert.equal(ctrl.isComposing, false);
  // Trailing duplicate input event fired by Safari / Android WebView right after compositionend
  advance(5);
  el.value = `${IME_SENTINEL}你好`;
  el.dispatch("input", { inputType: "insertText", isComposing: false, data: "你好" });

  assert.deepEqual(events, [{ type: "text_commit", text: "你好" }]);
});

test("Android Chrome: Backspace via beforeinput + input sends single Backspace key_tap", () => {
  const { el, events, advance } = setupController();
  el.dispatch("focus");

  const bi = el.dispatch("beforeinput", { inputType: "deleteContentBackward" });
  assert.equal(bi.prevented, true);
  // Even if mobile browser ignores preventDefault and fires input too
  advance(2);
  el.value = "";
  el.dispatch("input", { inputType: "deleteContentBackward" });

  assert.deepEqual(events, [{ type: "key_tap", keyCode: CODE_TO_MAC_KEYCODE.Backspace }]);
  assert.equal(el.value, IME_SENTINEL);
});

test("Android Chrome fallback: deleting sentinel with plain input event sends Backspace", () => {
  const { el, events } = setupController();
  el.dispatch("focus");
  el.value = "";
  el.dispatch("input", {});
  assert.deepEqual(events, [{ type: "key_tap", keyCode: CODE_TO_MAC_KEYCODE.Backspace }]);
  assert.equal(el.value, IME_SENTINEL);
});

test("Android Chrome: Enter via beforeinput insertLineBreak or input newline sends single Enter", () => {
  const { el, events, advance } = setupController();
  el.dispatch("focus");

  const bi = el.dispatch("beforeinput", { inputType: "insertLineBreak" });
  assert.equal(bi.prevented, true);
  advance(2);
  el.value = `${IME_SENTINEL}\n`;
  el.dispatch("input", { inputType: "insertLineBreak" });

  assert.deepEqual(events, [{ type: "key_tap", keyCode: CODE_TO_MAC_KEYCODE.Enter }]);

  advance(150);
  el.value = `${IME_SENTINEL}\n`;
  el.dispatch("input", {});
  assert.deepEqual(events, [
    { type: "key_tap", keyCode: CODE_TO_MAC_KEYCODE.Enter },
    { type: "key_tap", keyCode: CODE_TO_MAC_KEYCODE.Enter },
  ]);
});

test("iOS Safari: keydown with empty code maps Backspace/Enter and deduplicates subsequent beforeinput", () => {
  assert.equal(mapKeyCode({ code: "", key: "Backspace" }), CODE_TO_MAC_KEYCODE.Backspace);
  assert.equal(mapKeyCode({ code: "", key: "Enter" }), CODE_TO_MAC_KEYCODE.Enter);
  assert.equal(mapKeyCode({ code: "", key: "a" }), null);

  const { el, events, ctrl, advance } = setupController();
  el.dispatch("focus");

  ctrl.noteKeydownHandled(CODE_TO_MAC_KEYCODE.Backspace, "Backspace");
  advance(5);
  el.dispatch("beforeinput", { inputType: "deleteContentBackward" });
  el.value = "";
  el.dispatch("input", { inputType: "deleteContentBackward" });

  assert.deepEqual(events, []);
});

test("Desktop physical keyboard: keydown-handled printable key is not duplicated by input", () => {
  const { el, events, ctrl, advance } = setupController();
  el.dispatch("focus");

  ctrl.noteKeydownHandled(CODE_TO_MAC_KEYCODE.KeyA, "a");
  advance(5);
  el.value = `${IME_SENTINEL}a`;
  el.dispatch("input", { inputType: "insertText", data: "a" });

  assert.deepEqual(events, []);
});

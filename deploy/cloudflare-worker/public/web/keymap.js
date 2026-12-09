// Web KeyboardEvent.code -> macOS CGKeyCode mapping + cross-OS modifier bitmask
// Modifier bitmask matches proto/openuu.proto: 1=Shift, 2=Ctrl, 4=Opt/Alt, 8=Cmd/Meta

export const CODE_TO_MAC_KEYCODE = {
  KeyA: 0,
  KeyS: 1,
  KeyD: 2,
  KeyF: 3,
  KeyH: 4,
  KeyG: 5,
  KeyZ: 6,
  KeyX: 7,
  KeyC: 8,
  KeyV: 9,
  IntlBackslash: 10,
  KeyB: 11,
  KeyQ: 12,
  KeyW: 13,
  KeyE: 14,
  KeyR: 15,
  KeyY: 16,
  KeyT: 17,
  Digit1: 18,
  Digit2: 19,
  Digit3: 20,
  Digit4: 21,
  Digit6: 22,
  Digit5: 23,
  Equal: 24,
  Digit9: 25,
  Digit7: 26,
  Minus: 27,
  Digit8: 28,
  Digit0: 29,
  BracketRight: 30,
  KeyO: 31,
  KeyU: 32,
  BracketLeft: 33,
  KeyI: 34,
  KeyP: 35,
  Enter: 36,
  KeyL: 37,
  KeyJ: 38,
  Quote: 39,
  KeyK: 40,
  Semicolon: 41,
  Backslash: 42,
  Comma: 43,
  Slash: 44,
  KeyN: 45,
  KeyM: 46,
  Period: 47,
  Tab: 48,
  Space: 49,
  Backquote: 50,
  Backspace: 51,
  Escape: 53,
  MetaRight: 54,
  MetaLeft: 55,
  ShiftLeft: 56,
  CapsLock: 57,
  AltLeft: 58,
  ControlLeft: 59,
  ShiftRight: 60,
  AltRight: 61,
  ControlRight: 62,
  F17: 64,
  NumpadDecimal: 65,
  NumpadMultiply: 67,
  NumpadAdd: 69,
  NumLock: 71,
  NumpadDivide: 75,
  NumpadEnter: 76,
  NumpadSubtract: 78,
  F18: 79,
  F19: 80,
  NumpadEqual: 81,
  Numpad0: 82,
  Numpad1: 83,
  Numpad2: 84,
  Numpad3: 85,
  Numpad4: 86,
  Numpad5: 87,
  Numpad6: 88,
  Numpad7: 89,
  F20: 90,
  Numpad8: 91,
  Numpad9: 92,
  F5: 96,
  F6: 97,
  F7: 98,
  F3: 99,
  F8: 100,
  F9: 101,
  F11: 103,
  F13: 105,
  F16: 106,
  F14: 107,
  F10: 109,
  F12: 111,
  F15: 113,
  Insert: 114,
  Home: 115,
  PageUp: 116,
  Delete: 117,
  F4: 118,
  End: 119,
  F2: 120,
  PageDown: 121,
  F1: 122,
  ArrowLeft: 123,
  ArrowRight: 124,
  ArrowDown: 125,
  ArrowUp: 126,
};

export const LOCAL_IS_MAC = /Mac|iPhone|iPad|iPod/i.test(
  (typeof navigator !== "undefined" &&
    (navigator.userAgentData?.platform || navigator.platform || navigator.userAgent)) ||
    ""
);

const CROSS_OS_COMMON_SHORTCUTS = new Set([
  "KeyA",
  "KeyC",
  "KeyV",
  "KeyX",
  "KeyZ",
  "KeyY",
  "KeyS",
  "KeyF",
  "KeyP",
  "KeyR",
  "KeyW",
  "KeyT",
  "KeyN",
  "KeyL",
]);

/**
 * Computes OpenUU modifier bitmask (1=Shift, 2=Ctrl, 4=Alt/Opt, 8=Cmd/Meta),
 * automatically translating Ctrl <-> Cmd when local OS and remote Host OS differ.
 */
export function buildModifierMask(ev, remoteOs = "macos", smartSwap = true) {
  let shift = ev.shiftKey;
  let ctrl = ev.ctrlKey;
  let alt = ev.altKey;
  let meta = ev.metaKey;

  const remoteIsMac = String(remoteOs || "macos").toLowerCase().includes("mac");
  if (smartSwap && LOCAL_IS_MAC !== remoteIsMac) {
    const code = ev.code || "";
    if (!LOCAL_IS_MAC && remoteIsMac && ctrl && !meta && CROSS_OS_COMMON_SHORTCUTS.has(code)) {
      ctrl = false;
      meta = true;
    } else if (LOCAL_IS_MAC && !remoteIsMac && meta && !ctrl && CROSS_OS_COMMON_SHORTCUTS.has(code)) {
      meta = false;
      ctrl = true;
    }
  }

  let mask = 0;
  if (shift) mask |= 1;
  if (ctrl) mask |= 2;
  if (alt) mask |= 4;
  if (meta) mask |= 8;
  return mask;
}

const SPECIAL_KEY_TO_MAC_KEYCODE = {
  Backspace: CODE_TO_MAC_KEYCODE.Backspace,
  Enter: CODE_TO_MAC_KEYCODE.Enter,
  Tab: CODE_TO_MAC_KEYCODE.Tab,
  Escape: CODE_TO_MAC_KEYCODE.Escape,
  Delete: CODE_TO_MAC_KEYCODE.Delete,
  ArrowLeft: CODE_TO_MAC_KEYCODE.ArrowLeft,
  ArrowRight: CODE_TO_MAC_KEYCODE.ArrowRight,
  ArrowUp: CODE_TO_MAC_KEYCODE.ArrowUp,
  ArrowDown: CODE_TO_MAC_KEYCODE.ArrowDown,
  Home: CODE_TO_MAC_KEYCODE.Home,
  End: CODE_TO_MAC_KEYCODE.End,
  PageUp: CODE_TO_MAC_KEYCODE.PageUp,
  PageDown: CODE_TO_MAC_KEYCODE.PageDown,
};

export function mapKeyCode(ev) {
  if (ev.code && ev.code in CODE_TO_MAC_KEYCODE) {
    return CODE_TO_MAC_KEYCODE[ev.code];
  }
  // Mobile software keyboards (e.g. iOS Safari) often omit `ev.code` for non-printable keys
  if (ev.key && ev.key in SPECIAL_KEY_TO_MAC_KEYCODE) {
    return SPECIAL_KEY_TO_MAC_KEYCODE[ev.key];
  }
  return null;
}

/**
 * Returns true if the event is a plain printable character that should be left to
 * IME/text commit or key event cleanly without accidental double-input.
 */
export function isModifierOnlyCode(code) {
  return (
    code === "ShiftLeft" ||
    code === "ShiftRight" ||
    code === "ControlLeft" ||
    code === "ControlRight" ||
    code === "AltLeft" ||
    code === "AltRight" ||
    code === "MetaLeft" ||
    code === "MetaRight" ||
    code === "CapsLock"
  );
}

export const IME_SENTINEL = "\u200B";

/**
 * Unified IME / mobile software-keyboard input controller for an offscreen proxy
 * `<textarea>`. Handles:
 * - Composed text (`compositionstart` / `compositionend`) for CJK & swipe keyboards
 * - Non-composed text (`input`) for mobile ASCII, numbers, punctuation, emoji, paste
 * - Mobile Backspace / Delete / Enter via `beforeinput` + sentinel fallback
 * - Deduplication against physical `keydown`, `beforeinput`, and trailing post-composition `input`
 */
export function createImeInputController(
  inputEl,
  {
    isActive = () => true,
    onTextCommit,
    onKeyTap,
    now = () => (typeof performance !== "undefined" ? performance.now() : Date.now()),
  }
) {
  let isComposing = false;
  let hadSentinel = false;
  let lastCompositionText = "";
  let lastCompositionAt = -Infinity;
  let lastBeforeInputType = "";
  let lastBeforeInputAt = -Infinity;
  let lastKeydownCode = -1;
  let lastKeydownAt = -Infinity;
  let lastPhysicalKey = "";
  let lastPhysicalKeyAt = -Infinity;

  const stripSentinel = (value) => String(value ?? "").replace(/\u200B/g, "");

  const resetToSentinel = () => {
    inputEl.value = IME_SENTINEL;
    hadSentinel = true;
    try {
      if (
        typeof inputEl.setSelectionRange === "function" &&
        (typeof document === "undefined" || document.activeElement === inputEl)
      ) {
        inputEl.setSelectionRange(1, 1);
      }
    } catch {
      // ignore selection errors on detached / non-selectable elements
    }
  };

  const wasKeydownHandled = (keyCode) =>
    lastKeydownCode === keyCode && now() - lastKeydownAt < 80;

  const wasBeforeInputHandled = (kind) =>
    lastBeforeInputType === kind && now() - lastBeforeInputAt < 80;

  const onFocus = () => {
    if (!isComposing && !inputEl.value) {
      resetToSentinel();
    }
  };

  const onCompositionStart = () => {
    isComposing = true;
  };

  const onCompositionEnd = (e) => {
    isComposing = false;
    const text = stripSentinel(e?.data || inputEl.value);
    resetToSentinel();
    if (text && isActive()) {
      lastCompositionText = text;
      lastCompositionAt = now();
      onTextCommit?.(text);
    }
  };

  const onBeforeInput = (e) => {
    if (!isActive() || isComposing || e?.isComposing) return;
    const inputType = e?.inputType || "";
    if (inputType === "deleteContentBackward") {
      e?.preventDefault?.();
      resetToSentinel();
      if (!wasKeydownHandled(CODE_TO_MAC_KEYCODE.Backspace)) {
        lastBeforeInputType = "deleteContentBackward";
        lastBeforeInputAt = now();
        onKeyTap?.(CODE_TO_MAC_KEYCODE.Backspace);
      }
      return;
    }
    if (inputType === "deleteContentForward") {
      e?.preventDefault?.();
      resetToSentinel();
      if (!wasKeydownHandled(CODE_TO_MAC_KEYCODE.Delete)) {
        lastBeforeInputType = "deleteContentForward";
        lastBeforeInputAt = now();
        onKeyTap?.(CODE_TO_MAC_KEYCODE.Delete);
      }
      return;
    }
    if (inputType === "insertLineBreak" || inputType === "insertParagraph") {
      e?.preventDefault?.();
      resetToSentinel();
      if (!wasKeydownHandled(CODE_TO_MAC_KEYCODE.Enter)) {
        lastBeforeInputType = "insertLineBreak";
        lastBeforeInputAt = now();
        onKeyTap?.(CODE_TO_MAC_KEYCODE.Enter);
      }
    }
  };

  const onInput = (e) => {
    if (!isActive()) {
      resetToSentinel();
      return;
    }
    if (isComposing || e?.isComposing) return;

    const inputType = e?.inputType || "";
    if (inputType === "insertCompositionText" || inputType === "insertFromComposition") {
      resetToSentinel();
      return;
    }

    if (inputType === "deleteContentBackward") {
      const skip =
        wasBeforeInputHandled("deleteContentBackward") ||
        wasKeydownHandled(CODE_TO_MAC_KEYCODE.Backspace);
      resetToSentinel();
      if (!skip) onKeyTap?.(CODE_TO_MAC_KEYCODE.Backspace);
      return;
    }

    if (inputType === "deleteContentForward") {
      const skip =
        wasBeforeInputHandled("deleteContentForward") ||
        wasKeydownHandled(CODE_TO_MAC_KEYCODE.Delete);
      resetToSentinel();
      if (!skip) onKeyTap?.(CODE_TO_MAC_KEYCODE.Delete);
      return;
    }

    if (inputType === "insertLineBreak" || inputType === "insertParagraph") {
      const skip =
        wasBeforeInputHandled("insertLineBreak") ||
        wasKeydownHandled(CODE_TO_MAC_KEYCODE.Enter);
      resetToSentinel();
      if (!skip) onKeyTap?.(CODE_TO_MAC_KEYCODE.Enter);
      return;
    }

    const rawVal = String(inputEl.value ?? "");
    // Fallback when mobile browser deletes the sentinel without setting `inputType`
    if (rawVal === "" && hadSentinel && !e?.data) {
      const skip =
        wasBeforeInputHandled("deleteContentBackward") ||
        wasKeydownHandled(CODE_TO_MAC_KEYCODE.Backspace);
      resetToSentinel();
      if (!skip) onKeyTap?.(CODE_TO_MAC_KEYCODE.Backspace);
      return;
    }

    const text = stripSentinel(rawVal);
    resetToSentinel();
    if (!text) return;

    // Deduplicate trailing `input` fired immediately after `compositionend`
    if (lastCompositionText && text === lastCompositionText && now() - lastCompositionAt < 100) {
      lastCompositionText = "";
      return;
    }

    // Deduplicate if physical `keydown` just handled this exact printable key
    if (
      inputType !== "insertFromPaste" &&
      text.length === 1 &&
      lastPhysicalKey &&
      text === lastPhysicalKey &&
      now() - lastPhysicalKeyAt < 50
    ) {
      lastPhysicalKey = "";
      return;
    }

    if (text === "\n" || text === "\r\n") {
      if (
        !wasBeforeInputHandled("insertLineBreak") &&
        !wasKeydownHandled(CODE_TO_MAC_KEYCODE.Enter)
      ) {
        onKeyTap?.(CODE_TO_MAC_KEYCODE.Enter);
      }
      return;
    }

    onTextCommit?.(text);
  };

  inputEl.addEventListener("focus", onFocus);
  inputEl.addEventListener("compositionstart", onCompositionStart);
  inputEl.addEventListener("compositionend", onCompositionEnd);
  inputEl.addEventListener("beforeinput", onBeforeInput);
  inputEl.addEventListener("input", onInput);

  return {
    get isComposing() {
      return isComposing;
    },
    noteKeydownHandled(keyCode, key = "") {
      lastKeydownCode = keyCode;
      lastKeydownAt = now();
      if (typeof key === "string" && key.length === 1) {
        lastPhysicalKey = key;
        lastPhysicalKeyAt = now();
      }
    },
    reset() {
      isComposing = false;
      resetToSentinel();
    },
    destroy() {
      inputEl.removeEventListener("focus", onFocus);
      inputEl.removeEventListener("compositionstart", onCompositionStart);
      inputEl.removeEventListener("compositionend", onCompositionEnd);
      inputEl.removeEventListener("beforeinput", onBeforeInput);
      inputEl.removeEventListener("input", onInput);
    },
  };
}

import test from "node:test";
import assert from "node:assert/strict";
import {
  computeWorkbenchGeometry,
  inputTypeBlocksEscape,
  isEscapeBlockedTarget,
  isImeComposing,
  isWorkbenchHeadStuck,
  pageShellTransformOffset,
  scrollElementToTop,
  shouldCloseWorkbenchOnEscape,
  workbenchOffsetTop,
  type EscapeCloseContext,
  type ScrollToTarget,
  type WorkbenchScrollGeometry,
} from "./bilibiliScroll.ts";

// Workbench content offset is 122px: at scrollTop 127 its rect sits 5px above
// the scrollport top and the header is pinned there.
test("pageShellTransformOffset isolates PageTransition's vertical translation", () => {
  // Content origin is mainTop + borderTop - scrollTop = 100 + 0.5 - 127.
  assert.equal(pageShellTransformOffset(100, 0.5, 127, -26.5), 0);
  assert.equal(pageShellTransformOffset(100, 0.5, 127, -22.5), 4);
  assert.equal(pageShellTransformOffset(100, 0.5, 127, null), 0);
});

test("workbench geometry stays scroll-true while the page shell is translating", () => {
  // The same workbench (offset 122) measured without and with a 4px
  // PageTransition transform must produce identical corrected geometry.
  const base = {
    scrollTop: 127,
    mainTop: 100,
    mainClientTop: 0.5,
    workbenchBottom: 1795.5,
    pageShellTop: -26.5,
  };
  const atRest = computeWorkbenchGeometry({
    ...base,
    workbenchTop: -4.5,
    headTop: 100.5,
  });
  const transitioning = computeWorkbenchGeometry({
    ...base,
    workbenchTop: -0.5,
    workbenchBottom: 1799.5,
    headTop: 104.5,
    pageShellTop: -22.5,
  });
  assert.deepEqual(transitioning, atRest);
  assert.equal(transitioning.workbenchTop, -4.5);
  assert.equal(transitioning.headTop, 100.5);
  assert.equal(transitioning.workbenchBottom, 1795.5);
  assert.equal(
    isWorkbenchHeadStuck(transitioning),
    true,
    "the sticky state must not vanish while the page transition is animating",
  );
});

const baseGeometry: WorkbenchScrollGeometry = {
  scrollTop: 127,
  mainTop: 100,
  mainClientTop: 0.5,
  workbenchTop: 96,
  workbenchBottom: 2000,
  headTop: 100.5,
};

test("workbenchOffsetTop measures the workbench relative to the scroll content", () => {
  assert.equal(workbenchOffsetTop(100, 222, 1022), 1144);
  assert.equal(workbenchOffsetTop(0, 0, 500), 500);
});

test("sticky header and back-to-top only activate once scrolled past the workbench top", () => {
  // The control stays hidden at exact top alignment and within the 4px
  // hysteresis band; the first real scroll past it reveals the control.
  assert.equal(
    isWorkbenchHeadStuck({ ...baseGeometry, scrollTop: 122, workbenchTop: 101 }),
    false,
  );
  assert.equal(
    isWorkbenchHeadStuck({ ...baseGeometry, scrollTop: 126, workbenchTop: 97 }),
    false,
  );
  assert.equal(isWorkbenchHeadStuck(baseGeometry), true);
  // The header must actually be pinned to the viewport top.
  assert.equal(isWorkbenchHeadStuck({ ...baseGeometry, headTop: 120 }), false);
  assert.equal(isWorkbenchHeadStuck({ ...baseGeometry, headTop: 80 }), false);
  // Near the bottom edge of the workbench the header is about to leave the
  // scrollport; the control should not linger over the next section.
  assert.equal(
    isWorkbenchHeadStuck({ ...baseGeometry, workbenchBottom: 170 }),
    false,
  );
});

const openEscapeContext: EscapeCloseContext = {
  key: "Escape",
  defaultPrevented: false,
  isComposing: false,
  collectionsActive: true,
  dialogOpen: false,
  appInert: false,
  blockedTarget: false,
};

test("Escape closes collections only from a clean, active workbench context", () => {
  assert.equal(shouldCloseWorkbenchOnEscape(openEscapeContext), true);
  const rejected: Array<Partial<EscapeCloseContext>> = [
    { key: "Enter" },
    { defaultPrevented: true },
    { isComposing: true },
    { collectionsActive: false },
    { dialogOpen: true },
    { appInert: true },
    { blockedTarget: true },
  ];
  for (const override of rejected) {
    assert.equal(
      shouldCloseWorkbenchOnEscape({ ...openEscapeContext, ...override }),
      false,
      JSON.stringify(override),
    );
  }
});

test("scrollElementToTop uses smooth scrolling only when motion is allowed", () => {
  const calls: Array<{ top: number; behavior: ScrollBehavior }> = [];
  const target: ScrollToTarget = {
    scrollTop: 500,
    scrollTo(options) {
      calls.push(options);
      this.scrollTop = options.top;
    },
  };

  scrollElementToTop(target, 122, true, false);
  assert.deepEqual(calls, [{ top: 122, behavior: "smooth" }]);
  assert.equal(target.scrollTop, 122);

  target.scrollTop = 500;
  scrollElementToTop(target, 122, true, true);
  assert.equal(calls.length, 1, "reduced motion must bypass scrollTo");
  assert.equal(target.scrollTop, 122);

  target.scrollTop = 500;
  scrollElementToTop(target, -30, false, false);
  assert.equal(calls.length, 1, "instant scroll must assign scrollTop");
  assert.equal(target.scrollTop, 0);

  const fallback: ScrollToTarget = { scrollTop: 300 };
  scrollElementToTop(fallback, 140, true, false);
  assert.equal(fallback.scrollTop, 140);
});

class StubEscapeTarget {
  private readonly matchedSelector: string | null;
  private readonly attributes: Record<string, string>;

  constructor(
    matchedSelector: string | null,
    attributes: Record<string, string> = {},
  ) {
    this.matchedSelector = matchedSelector;
    this.attributes = attributes;
  }

  closest(selector: string): StubEscapeTarget | null {
    return selector === this.matchedSelector ? this : null;
  }

  getAttribute(name: string): string | null {
    return this.attributes[name] ?? null;
  }
}

test("IME guard catches WebKit's post-composition keyCode 229 keydown", () => {
  assert.equal(isImeComposing({ isComposing: true, keyCode: 13 }), true);
  assert.equal(isImeComposing({ isComposing: false, keyCode: 229 }), true);
  assert.equal(isImeComposing({ isComposing: false, keyCode: 13 }), false);
});

test("only text-entry inputs block Escape", () => {
  for (const type of [null, "", "text", "search", "url", "email", "password"]) {
    assert.equal(inputTypeBlocksEscape(type), true, String(type));
  }
  for (const type of ["checkbox", "radio", "button", "submit", "file", "range"]) {
    assert.equal(inputTypeBlocksEscape(type), false, type);
  }
});

test("Escape is blocked on text controls, dialogs, and editable hosts", () => {
  const globals = globalThis as { Element?: unknown };
  const previousElement = globals.Element;
  globals.Element = StubEscapeTarget;
  const asEventTarget = (value: unknown) => value as EventTarget;
  try {
    assert.equal(isEscapeBlockedTarget(null), false);
    assert.equal(isEscapeBlockedTarget("body"), false);
    assert.equal(
      isEscapeBlockedTarget(
        asEventTarget(new StubEscapeTarget("input", { type: "search" })),
      ),
      true,
    );
    assert.equal(
      isEscapeBlockedTarget(
        asEventTarget(new StubEscapeTarget("input", { type: "checkbox" })),
      ),
      false,
    );
    assert.equal(
      isEscapeBlockedTarget(asEventTarget(new StubEscapeTarget("textarea, select"))),
      true,
    );
    assert.equal(
      isEscapeBlockedTarget(
        asEventTarget(new StubEscapeTarget('[role="dialog"][aria-modal="true"]')),
      ),
      true,
    );
    assert.equal(
      isEscapeBlockedTarget(
        asEventTarget(
          new StubEscapeTarget("[contenteditable]", {
            contenteditable: "plaintext-only",
          }),
        ),
      ),
      true,
    );
    assert.equal(
      isEscapeBlockedTarget(
        asEventTarget(
          new StubEscapeTarget("[contenteditable]", {
            contenteditable: "false",
          }),
        ),
      ),
      false,
    );
  } finally {
    globals.Element = previousElement;
  }
});

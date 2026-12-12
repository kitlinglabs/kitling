import { always } from "@antithesishq/bombadil";
import {
  actions,
  extract,
  weighted,
  type ActionTemplate,
} from "@antithesishq/bombadil/external";
import {
  type GpuiState,
  advanceClock,
  alwaysSettles,
  clickInteractive,
  keyboardNavigation,
  noErrorLogs,
  noRuleViolations,
  scrollViews,
} from "./gpui-defaults.ts";

export {
  alwaysSettles,
  noErrorLogs,
  noRuleViolations,
  advanceClock,
  clickInteractive,
  keyboardNavigation,
  scrollViews,
};

const routeState = extract((state: GpuiState) => {
  const alerts = state.elements.filter(
    (el) => el.visible && el.role === "alert",
  );
  const emptyStates = state.elements.filter(
    (el) =>
      el.visible &&
      el.role === "status" &&
      (el.id === "empty" ||
        el.id.endsWith("-empty") ||
        el.id.endsWith("-empty-state")),
  );
  const listItems = state.elements.filter(
    (el) =>
      el.visible &&
      (el.role === "listitem" ||
        el.role === "listboxoption" ||
        el.role === "treeitem") &&
      !el.id.startsWith("sidebar-"),
  );
  const focusedTextbox = state.elements.some(
    (el) =>
      el.visible &&
      el.focus === "focused" &&
      (el.role === "textinput" ||
        el.role === "searchinput" ||
        el.role === "multilinetextinput"),
  );
  return {
    route: state.app?.route ?? null,
    theme: state.app?.theme ?? "light",
    width: state.viewport[0],
    sheetDepth: state.sheet_depth,
    hasAlert: alerts.length > 0,
    hasEmptyState: emptyStates.length > 0,
    hasRefreshFailed: state.elements.some(
      (el) => el.visible && el.id.endsWith("-refresh-failed"),
    ),
    hasLoadError: state.elements.some(
      (el) => el.visible && el.id.endsWith("-load-error"),
    ),
    listItemCount: listItems.length,
    focusedTextbox,
    hasFaults: (state.app?.active_faults.length ?? 0) > 0,
  };
});

// An alert (failure) and an empty state ("no items yet") must never coexist on screen.
export const neverAlertBesideEmptyState = always(
  () => !(routeState.current.hasAlert && routeState.current.hasEmptyState),
);

// A failed refresh on an already-loaded route must never replace content with a full-page load error.
export const refreshFailureNeverShowsFullLoadError = always(
  () =>
    !(
      routeState.current.hasRefreshFailed && routeState.current.hasLoadError
    ),
);

// Route navigation via real macOS shortcuts.
export const routeShortcuts = weighted([
  [3, { Key: { chord: "cmd-1" } }],
  [2, { Key: { chord: "cmd-2" } }],
  [2, { Key: { chord: "cmd-3" } }],
  [2, { Key: { chord: "cmd-4" } }],
  [2, { Key: { chord: "cmd-5" } }],
  [2, { Key: { chord: "cmd-6" } }],
  [2, { Key: { chord: "cmd-," } }],
  [1, { Key: { chord: "cmd-shift-r" } }],
]);

// Domain text inputs when a textbox holds keyboard focus.
const SAMPLE_TEXTS = [
  "review",
  "sql",
  "commit",
  "zzz",
  "Daily standup",
  "Release notes",
];

export const typeDomainText = actions(() => {
  if (!routeState.current.focusedTextbox) {
    return [];
  }
  return SAMPLE_TEXTS.map(
    (text): ActionTemplate => ({ TypeText: { text } }),
  );
});

// Toggle compact <-> regular widths and light <-> dark theme during exploration.
export const responsiveAndTheme = weighted([
  [1, { Resize: { width: 720, height: 800 } }],
  [1, { Resize: { width: 1280, height: 800 } }],
  [1, { Custom: { action: { kind: "set_theme", theme: "dark" } } }],
  [1, { Custom: { action: { kind: "set_theme", theme: "light" } } }],
]);

// Fault injection over Kitling's VerifyFaults + simulated clock advancement.
export const faultInjection = actions(() => {
  if (routeState.current.hasFaults) {
    return [
      { Custom: { action: { kind: "clear_faults" } } },
      { AdvanceClock: { ms: 4000 } },
    ];
  }
  return [
    {
      Custom: {
        action: {
          kind: "set_faults",
          faults: [
            {
              read: "read_resource_page",
              answer: "fail",
              after_rows: true,
            },
          ],
        },
      },
    },
    {
      Custom: {
        action: {
          kind: "set_faults",
          faults: [
            {
              read: "read_resource_page",
              answer: "busy",
              times: 2,
            },
          ],
        },
      },
    },
    {
      Custom: {
        action: {
          kind: "set_faults",
          faults: [
            {
              read: "read_prompt_page",
              answer: "fail",
            },
          ],
        },
      },
    },
  ];
});


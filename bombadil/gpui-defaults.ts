import { always } from "@antithesishq/bombadil";
import {
  actions,
  extract,
  weighted,
  type ActionTemplate,
} from "@antithesishq/bombadil/external";

export type ElementNode = {
  id: string;
  path: string[];
  role: string | null;
  label: string | null;
  description: string | null;
  placeholder: string | null;
  value: string | null;
  bounds: [number, number, number, number];
  visible: boolean;
  focus: "focused" | "unfocused" | "binding_missed" | "unknown";
  disabled: boolean | null;
  selected: boolean | null;
  checked: boolean | null;
  indeterminate: boolean | null;
  expanded: boolean | null;
  semantic_proxy: boolean;
  interactive: boolean;
};

export type TextNode = {
  path: string[];
  text: string;
  bounds: [number, number, number, number];
  visible: boolean;
  alternative: boolean;
};

export type RuleViolation = {
  expectation: string;
  actual: string;
};

export type KitlingAppExtra = {
  route: string | null;
  theme: "light" | "dark";
  active_faults: unknown[];
  library_counts: {
    resources: number | null;
    prompts: number | null;
    contexts: number | null;
  } | null;
  rule_violations: RuleViolation[];
  logs: {
    errors: string[];
    warns: string[];
  };
};

export type GpuiState = {
  viewport: [number, number];
  active_window: "root" | "sheet";
  sheet_depth: number;
  settled: boolean;
  elements: ElementNode[];
  texts: TextNode[];
  app?: KitlingAppExtra;
};

export const settled = extract((state: GpuiState) => state.settled);

export const ruleViolations = extract(
  (state: GpuiState) => state.app?.rule_violations ?? [],
);

export const errorLogs = extract(
  (state: GpuiState) => state.app?.logs.errors ?? [],
);

export const interactiveElements = extract((state: GpuiState) =>
  state.elements
    .filter(
      (el) =>
        el.visible &&
        el.interactive &&
        el.disabled !== true &&
        el.bounds[2] > 1 &&
        el.bounds[3] > 1,
    )
    .map((el) => ({
      id: el.id,
      path: el.path,
      role: el.role,
      label: el.label,
    })),
);

export const scrollAreas = extract((state: GpuiState) =>
  state.elements
    .filter(
      (el) =>
        el.visible &&
        el.role === "scrollview" &&
        el.bounds[2] > 10 &&
        el.bounds[3] > 10,
    )
    .map((el) => ({
      cx: el.bounds[0] + el.bounds[2] * 0.5,
      cy: el.bounds[1] + el.bounds[3] * 0.5,
    })),
);

export const alwaysSettles = always(() => settled.current);

export const noRuleViolations = always(
  () => ruleViolations.current.length === 0,
);

export const noErrorLogs = always(() => errorLogs.current.length === 0);

const DYNAMIC_ID_RE =
  /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|^(?:input|view)-\d+$|^index-path\(/i;

function isStableId(id: string | null): id is string {
  return id !== null && id.length > 0 && !DYNAMIC_ID_RE.test(id);
}

export const clickInteractive = actions(() => {
  const candidates: ActionTemplate[] = interactiveElements.current.map((el) => {
    if (el.label !== null && el.role !== null) {
      const target: { id?: string; role: string; label: string } = {
        role: el.role,
        label: el.label,
      };
      if (isStableId(el.id)) {
        target.id = el.id;
      }
      return { ClickTarget: { target } };
    }
    return { ClickElement: { path: el.path } };
  });
  return candidates;
});

export const keyboardNavigation = weighted([
  [4, { Key: { chord: "tab" } }],
  [2, { Key: { chord: "shift-tab" } }],
  [3, { Key: { chord: "enter" } }],
  [4, { Key: { chord: "escape" } }],
  [2, { Key: { chord: "down" } }],
  [2, { Key: { chord: "up" } }],
  [2, { Key: { chord: "cmd-k" } }],
]);

export const scrollViews = actions(() =>
  scrollAreas.current.flatMap((area): ActionTemplate[] => [
    { Scroll: { x: area.cx, y: area.cy, dy: -160 } },
    { Scroll: { x: area.cx, y: area.cy, dy: 160 } },
  ]),
);

export const advanceClock = weighted([
  [3, { AdvanceClock: { ms: 100 } }],
  [2, { AdvanceClock: { ms: 500 } }],
]);

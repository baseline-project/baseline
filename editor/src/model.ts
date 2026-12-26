// What the server gives the editor (admin::editor::Data), and the editor's own state.

export type Values = Record<string, unknown>;

export interface Section {
  id: string;
  type: string;
  values: Values;
}

export interface Field {
  name: string;
  label: string;
  kind: "text" | "formatted" | "number" | "boolean" | "date" | "link" | "email" | "reference" | "media" | "list";
  required: boolean;
  help: string;
  many: boolean;
  default?: unknown;
  options?: [string, string][];
  max?: number;
}

export interface SectionType {
  label: string;
  description: string;
  icon: string;
  fields: Field[];
}

export interface Problem {
  section: string;
  label: string;
  title: string;
  message: string;
  fix: string;
  rule: string;
  /** A heading that skips a level: the level it should be. */
  level?: number;
  /** The words of the element the problem is about. */
  target: string;
}

export interface Checks {
  count: number;
  items: Problem[];
  rail: { title: string; passed: boolean; note: string }[];
}

export interface Suggestion {
  id: string;
  section: string;
  by: string;
  agent: boolean;
  says: string;
  tracked: Record<string, string | string[]>;
}

export interface Other {
  session: string;
  name: string;
  kind: string;
  section: string | null;
}

export interface Data {
  item: {
    id: string;
    title: string;
    path: string;
    type_label: string;
    status: string;
    status_label: string;
    /** The words for a phone. */
    status_short: string;
    next_revision: number;
    published_revision: number | null;
  };
  session: string;
  version: number | null;
  base: string;
  values: Values;
  sections: Section[];
  types: Record<string, SectionType>;
  allowed: string[];
  /** What a Listing section can show, and how: content types, and saved listings by their type. */
  listable: { types: Record<string, { calendar: boolean; filters: [string, string][] }>; listings: Record<string, string> };
  suggestions: Suggestion[];
  checks: Checks;
  presence: Other[];
  me: { id: string; name: string };
  icons: Record<string, string>;
  css: string;
  font: string;
  can_submit: boolean;
  resumed: boolean;
  media: Record<string, MediaInfo>;
  pick: [string, string] | null;
  arrived: string;
}

export interface MediaInfo {
  name: string;
  alt: string;
  decorative: boolean;
  thumb: string;
  image: boolean;
}

/** The pseudo-section for the page head when the page has no Page head section. */
export const HEAD = "head";

export const data: Data = JSON.parse(document.getElementById("ie-data")!.textContent || "{}");

export const S = {
  values: data.values as Values,
  sections: data.sections,
  base: data.base,
  version: data.version,
  checks: data.checks,
  suggestions: data.suggestions,
  others: data.presence,
  /** The selected section id, or HEAD, or null. */
  selected: null as string | null,
  /** Edits not yet saved: bumped on every change. */
  seq: 0,
  savedSeq: 0,
  /** Sections the server should draw again on the next save. */
  rerender: new Set<string>(),
  canSubmit: data.can_submit,
  status: data.item.status,
  statusLabel: data.item.status_label,
  statusShort: data.item.status_short,
};

export const dirty = () => S.seq !== S.savedSeq;

export function typeOf(id: string): string {
  if (id === HEAD) return "page_head";
  return S.sections.find((s) => s.id === id)?.type ?? "";
}

export function label(id: string): string {
  if (id === HEAD) return "Page head";
  return data.types[typeOf(id)]?.label ?? "Section";
}

export function section(id: string): Section | undefined {
  return S.sections.find((s) => s.id === id);
}

/** Values a field of section `id` lives in: the item's own for the page head. */
export function valuesOf(id: string): Values {
  const t = typeOf(id);
  if (t === "page_head") return S.values;
  return section(id)?.values ?? {};
}

export function fieldsOf(id: string): Field[] {
  if (typeOf(id) === "page_head") return data.types["@item"]?.fields ?? [];
  return data.types[typeOf(id)]?.fields ?? [];
}

export function changed() {
  S.seq++;
}

export function uuid(): string {
  return crypto.randomUUID();
}

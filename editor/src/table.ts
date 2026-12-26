// A Table section's rows, read as the server reads them (content::table): enough of it to tell
// an editor what they have while they paste or type. The server's word is the one that counts.

import { plural } from "./dom";

/** Lines of text into cells: split at tabs (a spreadsheet's), or at | when a line has none. */
export function grid(rows: unknown): string[][] {
  const lines = (Array.isArray(rows) ? rows : [rows ?? ""]).flatMap((x) => String(x).split("\n"));
  const all = lines
    .map((l) => l.split(l.includes("\t") ? "\t" : "|").map((c) => c.trim()))
    .filter((r) => r.some(Boolean) && !r.every((c) => !c || /^:?-{3,}:?$/.test(c)));
  const used = new Set(all.flatMap((r) => r.map((c, i) => (c ? i : -1))));
  return all.map((r) => r.filter((_, i) => used.has(i)));
}

/** "3 rows, 2 columns", or what a table still needs. The words are content::table::note's. */
export function tableNote(rows: unknown): string {
  const g = grid(rows);
  if (!g.length) return "Empty";
  const columns = Math.max(...g.map((r) => r.length));
  if (columns < 2) return "One column: a table needs two";
  if (g.length < 2) return "Only the column names so far";
  return `${plural(g.length - 1, "row", "rows")}, ${plural(columns, "column", "columns")}`;
}

/** A spreadsheet's cell with a line break in it is copied in quotes: put on one line, as the
 *  server would. */
const oneLine = (text: string) =>
  text.replace(/(^|[\t\n])"((?:[^"\t]|"")*\n(?:[^"\t]|"")*)"(?=[\t\n]|$)/g, (_, b, cell) => b + cell.replace(/""/g, '"').replace(/[^\S\u00a0\u202f]+/g, " "));

/** The text as the lines a save sends. Nothing is trimmed: a line may start with a tab. */
export function lines(text: string): string[] {
  const t = text.replace(/\r\n?/g, "\n");
  return (t.includes("\t") ? oneLine(t) : t).split("\n").filter((l) => l.trim());
}

import { z } from "zod";
import { compareVersions, SEMVER } from "./releaseVersion";
import { RELEASE_COMPONENTS, RELEASE_COMPONENT_LABELS, type ReleaseComponent } from "./releaseComponents";

export const RELEASES_URL = "https://github.com/TrogonStack/trogonai/releases";
const RAW_DOCS_URL = "https://raw.githubusercontent.com/TrogonStack/trogonai/main/docs";

/** Months that keep their own group on the index; older notes share "Earlier releases". */
const RECENT_MONTHS = 4;

const DAY = /^(\d{4})-(\d{2})-(\d{2})(?:T00:00:00(?:\.000)?Z)?$/;

/**
 * YAML reads an unquoted `2026-12-09` as a Date at UTC midnight, and the page data that reaches the
 * browser carries it as an ISO string. Both normalize to `YYYY-MM-DD`.
 */
const ReleaseDate = z.union([z.date(), z.string()]).transform((value, ctx) => {
  const day = value instanceof Date ? value.toISOString().slice(0, 10) : DAY.exec(value)?.slice(1, 4).join("-");
  const valid = day !== undefined && !Number.isNaN(Date.parse(`${day}T00:00:00Z`)) && new Date(`${day}T00:00:00Z`).toISOString().startsWith(day);

  if (!valid) {
    ctx.addIssue({ code: "custom", message: "Expected a date in YYYY-MM-DD format" });
    return z.NEVER;
  }

  return day;
});

const ReleaseFrontmatter = z
  .object({
    component: z.enum(RELEASE_COMPONENTS),
    version: z.string().regex(SEMVER, "Expected a semantic version without a leading v or build metadata, such as 0.1.0"),
    date: ReleaseDate,
    summary: z.string().trim().min(1),
    aka: z.string().trim().min(1).optional(),
  })
  .strict();

export type ReleaseNote = {
  url: string;
  component: ReleaseComponent;
  componentLabel: string;
  version: string;
  /** Display name such as "TrogonAI Agent v0.1.0", the H1 the note starts with. */
  title: string;
  /** Optional nickname shown in the release list, such as "Agent 1.0". */
  aka: string | undefined;
  tag: string;
  date: string;
  summary: string;
  githubUrl: string;
  markdownUrl: string;
};

export type ReleaseGroup = {
  id: string;
  label: string;
  releases: ReleaseNote[];
};

/**
 * Validates the `release` frontmatter of one note. `source` names the file in errors, and
 * `relativePath` is the path under the docs root, such as `releases/trogonai-agent/v0.1.0/index.md`.
 * Each note is a directory index so its URL ends in a slash: a static host can read the dots in
 * `v0.1.0` as a file extension and skip the clean URL lookup.
 */
export function parseReleaseNote(source: string, relativePath: string, raw: unknown): ReleaseNote {
  const result = ReleaseFrontmatter.safeParse(raw);

  if (!result.success) {
    throw new Error(`${source}\n\n${z.prettifyError(result.error)}`);
  }

  const release = result.data;
  const expected = `releases/${release.component}/v${release.version}/index.md`;

  if (relativePath !== expected) {
    throw new Error(`${source}\n\nExpected the note path to match its frontmatter: docs/${expected}`);
  }

  const tag = `${release.component}@v${release.version}`;
  const componentLabel = RELEASE_COMPONENT_LABELS[release.component];

  return {
    url: `/releases/${release.component}/v${release.version}/`,
    component: release.component,
    componentLabel,
    version: release.version,
    title: `${componentLabel} v${release.version}`,
    aka: release.aka,
    tag,
    date: release.date,
    summary: release.summary,
    githubUrl: `${RELEASES_URL}/tag/${encodeURIComponent(tag)}`,
    markdownUrl: `${RAW_DOCS_URL}/${expected}`,
  };
}

/** Newest date first, then component, then version descending. */
export function compareReleaseNotes(left: ReleaseNote, right: ReleaseNote) {
  if (left.date !== right.date) return left.date < right.date ? 1 : -1;
  if (left.component !== right.component) return left.component < right.component ? -1 : 1;
  return compareVersions(right.version, left.version);
}

const MONTHS = [
  "January",
  "February",
  "March",
  "April",
  "May",
  "June",
  "July",
  "August",
  "September",
  "October",
  "November",
  "December",
];

/** Label such as "December 2026", computed from the calendar date without a time zone shift. */
export function formatMonth(date: string) {
  return `${MONTHS[Number(date.slice(5, 7)) - 1]} ${date.slice(0, 4)}`;
}

/** Long date such as "9 December 2026". */
export function formatDay(date: string) {
  return `${Number(date.slice(8, 10))} ${formatMonth(date)}`;
}

/**
 * Groups notes that are already sorted newest first, keeping that order: one group for each of the
 * most recent months that have a release, then one "Earlier releases" group for everything older.
 * Counting months that have releases, not calendar months, keeps the page the same whenever it is
 * built.
 */
export function groupReleases(releases: ReleaseNote[]): ReleaseGroup[] {
  const groups: ReleaseGroup[] = [];
  const earlier: ReleaseGroup = { id: "earlier-releases", label: "Earlier releases", releases: [] };

  for (const release of releases) {
    const label = formatMonth(release.date);
    const current = groups[groups.length - 1];

    if (current?.label === label) {
      current.releases.push(release);
    } else if (groups.length < RECENT_MONTHS) {
      groups.push({ id: label.toLowerCase().replace(/\s+/g, "-"), label, releases: [release] });
    } else {
      earlier.releases.push(release);
    }
  }

  return earlier.releases.length === 0 ? groups : [...groups, earlier];
}

import fs from "node:fs";
import path from "node:path";
import matter from "gray-matter";
import type { MarkdownRenderer } from "vitepress";
import { parse as parseYaml } from "yaml";
import { z } from "zod";
import { RELEASE_COMPONENTS, RELEASE_COMPONENT_LABELS } from "./theme/releaseComponents";
import { compareReleaseNotes, parseReleaseNote, type ReleaseNote } from "./theme/releaseNote";
import { compareVersions } from "./theme/releaseVersion";

const AdrFrontmatter = z.object({
  number: z.string().regex(/^\d{4}$/),
  slug: z.string().min(1),
  status: z.enum(["draft", "accepted", "rejected", "superseded", "deprecated"]),
  date: z.coerce.date(),
});

type AdrRecord = {
  filePath: string;
  frontmatter: z.infer<typeof AdrFrontmatter>;
  title: string;
};

export async function readAdrRecords(rootDir: string): Promise<AdrRecord[]> {
  const adrDir = path.join(rootDir, "adr");
  const adrEntries = await fs.promises.readdir(adrDir, { withFileTypes: true });
  const files = adrEntries.filter(isFile).map(toFileName).filter(isAdrMarkdownFile).map(toAdrFilePath(adrDir));

  const records = files
    .sort()
    .map((filePath) => {
      const content = fs.readFileSync(filePath, "utf-8");
      const parsed = matter(content);
      const frontmatter = parseAdrFrontmatter(filePath, parsed.data);
      validateAdrPath(filePath, frontmatter);

      return {
        filePath,
        frontmatter,
        title: readTitle(filePath, parsed.content),
      };
    });

  validateUniqueAdrNumbers(records);

  return records.sort((left, right) => parseAdrNumber(left.frontmatter.number) - parseAdrNumber(right.frontmatter.number));
}

export function toAdrSidebarItem(record: AdrRecord) {
  return {
    text: record.title,
    link: `/adr/${record.frontmatter.number}-${record.frontmatter.slug}`,
  };
}

const GlossaryFrontmatter = z.object({
  term: z.string().min(1),
  section: z.string().min(1),
  order: z.number().int().nonnegative(),
});

type GlossaryRecord = {
  slug: string;
  frontmatter: z.infer<typeof GlossaryFrontmatter>;
};

const GLOSSARY_SECTION_ORDER = [
  "Repository and process",
  "Protocols and transports",
  "Event sourcing and the decider",
  "Agent execution model",
  "Third-party connections",
  "Channels and conversations",
  "Messaging and storage infrastructure",
  "WebAssembly execution",
  "Wire contracts and serialization",
  "Identity, security, and multi-tenancy",
  "Observability",
];

export async function readGlossaryRecords(rootDir: string): Promise<GlossaryRecord[]> {
  const glossaryDir = path.join(rootDir, "glossary");
  const entries = await fs.promises.readdir(glossaryDir, { withFileTypes: true });
  const files = entries.filter(isFile).map(toFileName).filter(isGlossaryMarkdownFile);

  return files.map((fileName) => {
    const filePath = path.join(glossaryDir, fileName);
    const parsed = matter(fs.readFileSync(filePath, "utf-8"));

    return {
      slug: path.basename(fileName, ".md"),
      frontmatter: parseGlossaryFrontmatter(filePath, parsed.data),
    };
  });
}

export function toGlossarySidebarGroups(records: GlossaryRecord[]) {
  const recordsBySection = new Map<string, GlossaryRecord[]>();

  for (const record of records) {
    const section = record.frontmatter.section;
    const sectionRecords = recordsBySection.get(section) ?? [];
    sectionRecords.push(record);
    recordsBySection.set(section, sectionRecords);
  }

  const sections = [...recordsBySection.keys()].sort(compareGlossarySections);

  return sections.map((section) => ({
    text: section,
    collapsed: true,
    items: (recordsBySection.get(section) ?? [])
      .sort((left, right) => left.frontmatter.order - right.frontmatter.order)
      .map((record) => ({ text: record.frontmatter.term, link: `/glossary/${record.slug}` })),
  }));
}

function compareGlossarySections(left: string, right: string) {
  const leftIndex = GLOSSARY_SECTION_ORDER.indexOf(left);
  const rightIndex = GLOSSARY_SECTION_ORDER.indexOf(right);

  if (leftIndex === -1 || rightIndex === -1) {
    throw new Error(`Unknown glossary section. Add it to GLOSSARY_SECTION_ORDER: ${leftIndex === -1 ? left : right}`);
  }

  return leftIndex - rightIndex;
}

function parseGlossaryFrontmatter(filePath: string, data: unknown) {
  const result = GlossaryFrontmatter.safeParse(data);

  if (!result.success) {
    throw new Error(`${filePath}\n\n${z.prettifyError(result.error)}`);
  }

  return result.data;
}

function isGlossaryMarkdownFile(fileName: string) {
  return path.extname(fileName) === ".md" && fileName !== "index.md";
}

function parseAdrFrontmatter(filePath: string, data: unknown) {
  const result = AdrFrontmatter.safeParse(data);

  if (!result.success) {
    throw new Error(`${filePath}\n\n${z.prettifyError(result.error)}`);
  }

  return result.data;
}

function isFile(entry: fs.Dirent) {
  return entry.isFile();
}

function toFileName(entry: fs.Dirent) {
  return entry.name;
}

function isAdrMarkdownFile(fileName: string) {
  return path.extname(fileName) === ".md" && fileName !== "index.md";
}

function toAdrFilePath(adrDir: string) {
  return (fileName: string) => path.join(adrDir, fileName);
}

function validateAdrPath(filePath: string, frontmatter: z.infer<typeof AdrFrontmatter>) {
  const expectedFileName = `${frontmatter.number}-${frontmatter.slug}.md`;
  const actualFileName = path.basename(filePath);

  if (actualFileName !== expectedFileName) {
    throw new Error(`${filePath}\n\nExpected ADR filename to match frontmatter: ${expectedFileName}`);
  }
}

function validateUniqueAdrNumbers(records: AdrRecord[]) {
  const recordsByNumber = new Map<string, AdrRecord[]>();

  for (const record of records) {
    const number = record.frontmatter.number;
    const matchingRecords = recordsByNumber.get(number) ?? [];
    matchingRecords.push(record);
    recordsByNumber.set(number, matchingRecords);
  }

  const duplicates = [...recordsByNumber.entries()].filter(([, matchingRecords]) => matchingRecords.length > 1);

  if (duplicates.length === 0) {
    return;
  }

  const duplicateSummaries = duplicates.map(([number, matchingRecords]) => {
    const fileNames = matchingRecords.map((record) => path.basename(record.filePath)).join(", ");

    return `ADR#${number}: ${fileNames}`;
  });

  throw new Error(`ADR numbers must be unique.\n\n${duplicateSummaries.join("\n")}`);
}

function readTitle(filePath: string, content: string) {
  const title = content.match(/^#\s+(.+)$/m)?.[1];

  if (!title) {
    throw new Error(`${filePath}\n\nADR must have an H1 title.`);
  }

  return title;
}

function parseAdrNumber(number: string) {
  return Number.parseInt(number, 10);
}

type ProductAreaRecord = {
  link: string;
  name: string;
  order: number;
};

export async function readProductAreaRecords(rootDir: string): Promise<ProductAreaRecord[]> {
  const productDir = path.join(rootDir, "product");
  const entries = await fs.promises.readdir(productDir, { withFileTypes: true });
  const pages = [
    ...entries
      .filter(isFile)
      .map(toFileName)
      .filter(isNonIndexMarkdownFile)
      .map((fileName) => ({ filePath: path.join(productDir, fileName), link: `/product/${path.basename(fileName, ".md")}` })),
    ...entries
      .filter((entry) => entry.isDirectory())
      .map((entry) => ({ filePath: path.join(productDir, entry.name, "index.md"), link: `/product/${entry.name}/` }))
      .filter((page) => fs.existsSync(page.filePath)),
  ];

  return pages
    .map(({ filePath, link }) => {
      const product = matter(fs.readFileSync(filePath, "utf-8")).data.product;

      if (typeof product?.name !== "string" || typeof product?.order !== "number") {
        throw new Error(`${filePath}\n\nProduct pages must set product.name and product.order in frontmatter.`);
      }

      return { link, name: product.name, order: product.order };
    })
    .sort((left, right) => left.order - right.order);
}

export function toProductNavItem(record: ProductAreaRecord) {
  return { text: record.name, link: record.link };
}

function isNonIndexMarkdownFile(fileName: string) {
  return path.extname(fileName) === ".md" && fileName !== "index.md";
}

const repositoryUrl = "https://github.com/TrogonStack/trogonai";

/**
 * Pages link to repository files outside `docs/` with plain relative paths, which GitHub resolves
 * and the site cannot serve. The build turns those links into links to the same path on GitHub, so
 * the source keeps no host or branch and VitePress never sees a dead link.
 */
export function linkRepositoryFiles(md: MarkdownRenderer, rootDir: string, ref: string): void {
  const repoRoot = path.resolve(rootDir, "..");
  md.core.ruler.push("repository_links", (state) => {
    const page: string | undefined = state.env.relativePath;
    if (!page) return;
    for (const token of state.tokens) {
      for (const child of token.children ?? []) {
        if (child.type !== "link_open") continue;
        const href = child.attrGet("href");
        if (!href || /^[a-z][a-z0-9+.-]*:|^[#/]/i.test(href)) continue;
        const hashAt = href.indexOf("#");
        const beforeFragment = hashAt === -1 ? href : href.slice(0, hashAt);
        const fragment = hashAt === -1 ? undefined : href.slice(hashAt + 1);
        const queryAt = beforeFragment.indexOf("?");
        const target = queryAt === -1 ? beforeFragment : beforeFragment.slice(0, queryAt);
        const query = queryAt === -1 ? "" : beforeFragment.slice(queryAt);
        const resolved = path.resolve(rootDir, path.dirname(page), target);
        if (!path.relative(rootDir, resolved).startsWith("..")) continue;
        const repoPath = path.relative(repoRoot, resolved);
        if (repoPath.startsWith("..") || !fs.existsSync(resolved)) {
          throw new Error(`${page}: ${href} does not point at a file in the repository`);
        }
        const kind = fs.statSync(resolved).isDirectory() ? "tree" : "blob";
        const url = `${repositoryUrl}/${kind}/${ref}/${repoPath.split(path.sep).join("/")}${query}`;
        child.attrSet("href", fragment === undefined ? url : `${url}#${fragment}`);
      }
    }
  });
}

export function parseReleaseMarkdown(source: string, relativePath: string, markdown: string): ReleaseNote {
  // YAML 1.2 keeps dates as strings so an impossible day cannot roll over before validation.
  const { data } = matter(markdown, { engines: { yaml: (text: string) => parseYaml(text) } });
  return parseReleaseNote(source, relativePath, data.release);
}

export async function readReleaseNotes(rootDir: string): Promise<ReleaseNote[]> {
  const releasesDir = path.join(rootDir, "releases");
  const entries = await fs.promises.readdir(releasesDir, { withFileTypes: true });
  const notes: ReleaseNote[] = [];

  for (const entry of entries.filter((candidate) => candidate.isDirectory())) {
    const versions = await fs.promises.readdir(path.join(releasesDir, entry.name), { withFileTypes: true });

    for (const version of versions.filter((candidate) => candidate.isDirectory() && candidate.name.startsWith("v"))) {
      const filePath = path.join(releasesDir, entry.name, version.name, "index.md");

      if (!fs.existsSync(filePath)) {
        continue;
      }

      const relativePath = `releases/${entry.name}/${version.name}/index.md`;
      notes.push(parseReleaseMarkdown(filePath, relativePath, fs.readFileSync(filePath, "utf-8")));
    }
  }

  return notes.sort(compareReleaseNotes);
}

/**
 * One collapsible entry per release component, which is the tag prefix in `<component>@v<version>`,
 * holding its versions newest first. The first component starts open; VitePress opens any other
 * one when the current page is among its versions.
 */
export function toReleaseSidebarGroups(notes: ReleaseNote[]) {
  const components = RELEASE_COMPONENTS.filter((component) => notes.some((note) => note.component === component));

  if (components.length === 0) {
    return [];
  }

  return [
    {
      text: "Release notes",
      items: components.map((component, index) => ({
        text: RELEASE_COMPONENT_LABELS[component],
        collapsed: index > 0,
        items: notes
          .filter((note) => note.component === component)
          .sort((left, right) => compareVersions(right.version, left.version))
          .map((note) => ({ text: `v${note.version}`, link: note.url, docFooterText: note.title })),
      })),
    },
  ];
}

import { createContentLoader } from "vitepress";
import { parseReleaseMarkdown } from "../helpers";
import { compareReleaseNotes, type ReleaseNote } from "./releaseNote";

export type { ReleaseNote };

declare const data: ReleaseNote[];
export { data };

export default createContentLoader("releases/*/v*/index.md", {
  includeSrc: true,
  transform(pages) {
    return pages
      .map((page) => {
        const relativePath = `${page.url.slice(1)}index.md`;

        return parseReleaseMarkdown(page.url, relativePath, page.src!);
      })
      .sort(compareReleaseNotes);
  },
});

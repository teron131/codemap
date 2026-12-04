/** Shared `--graph` filter vocabulary, with name matching in both lanes and path glob matching for the working-tree graph. */

/** Relationship, degree, and entrypoint filters require the working-tree graph because ranked backend rows carry no edges. */
export type GraphSearchFilters = {
  label?: string;
  namePattern?: string;
  qnPattern?: string;
  filePattern?: string;
  relationship?: string;
  minDegree?: number;
  maxDegree?: number;
  excludeEntryPoints?: boolean;
  offset?: number;
};

export type GraphSearchOptions = GraphSearchFilters & { includeTests?: boolean };

const GRAPH_FILTER_KEYS = [
  "label",
  "namePattern",
  "qnPattern",
  "filePattern",
  "relationship",
  "minDegree",
  "maxDegree",
  "excludeEntryPoints",
  "offset",
] as const satisfies readonly (keyof GraphSearchFilters)[];

/** An unset flag and an explicit `false` both count as no filter. */
export function hasGraphFilters(filters: GraphSearchFilters): boolean {
  return GRAPH_FILTER_KEYS.some((key) => filters[key] !== undefined && filters[key] !== false);
}

/** Matches a regex, treating an invalid one such as `[` as a literal substring. */
export function matchesTextFilter(value: string | null, filter: string | undefined): boolean {
  if (filter === undefined) {
    return true;
  }
  if (value === null) {
    return false;
  }
  try {
    return new RegExp(filter).test(value);
  } catch {
    return value.includes(filter);
  }
}

/** Only `*` is special, spanning any text (including `/`) except line breaks, so `src/*.ts` matches `src/a/b.ts`; the pattern must cover the whole path. */
export function filePathFilter(filter: string | undefined): (value: string) => boolean {
  if (filter === undefined) {
    return () => true;
  }
  const [prefix = "", ...literals] = filter.split("*");
  const suffix = literals.pop();
  if (suffix === undefined) {
    return (value) => value === prefix;
  }
  const lineBreak = /[\n\r\u2028\u2029]/;
  // Taking the shortest gap to the next literal leaves all later matches possible without backtracking.
  return (value) => {
    if (!value.startsWith(prefix) || !value.endsWith(suffix)) {
      return false;
    }
    let offset = prefix.length;
    const end = value.length - suffix.length;
    for (const literal of literals) {
      const start = value.indexOf(literal, offset);
      if (start < 0 || lineBreak.test(value.slice(offset, start))) {
        return false;
      }
      offset = start + literal.length;
    }
    return offset <= end && !lineBreak.test(value.slice(offset, end));
  };
}

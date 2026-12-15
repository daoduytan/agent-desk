/**
 * Folds Vietnamese diacritics (NFC precomposed and macOS NFD combining marks)
 * and `đ`/`Đ` into lowercase ASCII tokens with collapsed whitespace.
 */
export function normalizeSearchText(input: string): string {
  return input
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/[đĐ]/g, "d")
    .toLowerCase()
    .replace(/\s+/g, " ")
    .trim();
}

/**
 * Checks whether every whitespace-separated token in `query` matches at least
 * one normalized field in `fields` (accent- and case-insensitive).
 */
export function matchesSearchQuery(
  query: string,
  fields: readonly string[]
): boolean {
  const normQuery = normalizeSearchText(query);
  if (normQuery.length === 0) return true;

  const tokens = normQuery.split(" ");
  const normFields = fields
    .map((field) => normalizeSearchText(field))
    .filter((field) => field.length > 0);
  if (normFields.length === 0) return false;

  return tokens.every((token) =>
    normFields.some((field) => field.includes(token))
  );
}

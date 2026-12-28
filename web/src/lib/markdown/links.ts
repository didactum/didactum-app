/** Schemes that run or embed something; a link naming one keeps its words and nothing else. */
export const safeHref = (href: string | undefined): string | undefined =>
  href && !/^\s*(javascript|data|vbscript):/i.test(href) ? href : undefined;

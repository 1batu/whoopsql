// Every measured number on the page. Measure again before publishing, then change it only here.
export const numbers = {
  /** What Docker downloads, compressed, in MB, for arm64. */
  image: 6,
  /** Memory of the idle program in MB, as Docker shows it. */
  idle: 1.5,
  /** The same while it works. */
  busy: 2,
  /** The database versions it was tried with. */
  mysql: '8.4',
  mariadb: '12',
  /** Days that old rows are kept. */
  kept: 7,
};

export const fill = (text: string, lang: string) =>
  text.replace(/\{(\w+)\}/g, (all, key) => { const n = numbers[key as keyof typeof numbers]; return n === undefined ? all : n.toLocaleString(lang); });

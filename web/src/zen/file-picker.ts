// Small pure helpers of the VM file picker (views/FilePicker.svelte).

/** localStorage key of the folder the picker was last in. */
export const LAST_DIR = 'zen.browser.pickdir';

/** A size as the app shows it elsewhere: `812 B`, `34 KB`, `1.2 MB`, `2.30 GB`. */
export const sizeText = (n: number) => (n < 1024 ? `${n} B` : n < 1024 ** 2 ? `${(n / 1024).toFixed(0)} KB` : n < 1024 ** 3 ? `${(n / 1024 ** 2).toFixed(1)} MB` : `${(n / 1024 ** 3).toFixed(2)} GB`);

/** The crumbs of a folder: from `~` inside home, from `/` elsewhere; each with the full path it opens. */
export function crumbsOf(dir: string, home: string): { label: string; path: string }[] {
  const inHome = !!home && (dir === home || dir.startsWith(home + '/'));
  const base = inHome ? home : '';
  const rest = dir.slice(base.length).split('/').filter(Boolean);
  return [{ label: inHome ? '~' : '/', path: inHome ? home : '/' }, ...rest.map((label, i) => ({ label, path: `${base}/${rest.slice(0, i + 1).join('/')}` }))];
}

/** The parent folder of an absolute path (`/` stays). */
export const parentOf = (dir: string) => dir.replace(/\/[^/]+\/?$/, '') || '/';

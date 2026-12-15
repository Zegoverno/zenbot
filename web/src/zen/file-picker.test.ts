import { describe, expect, it } from 'vitest';
import { crumbsOf, parentOf, sizeText } from './file-picker.ts';

describe('the VM file picker helpers', () => {
  it('crumbs start at ~ inside home and at / elsewhere', () => {
    expect(crumbsOf('/home/z', '/home/z')).toEqual([{ label: '~', path: '/home/z' }]);
    expect(crumbsOf('/home/z/code/a', '/home/z')).toEqual([{ label: '~', path: '/home/z' }, { label: 'code', path: '/home/z/code' }, { label: 'a', path: '/home/z/code/a' }]);
    expect(crumbsOf('/etc', '/home/z')).toEqual([{ label: '/', path: '/' }, { label: 'etc', path: '/etc' }]);
    expect(crumbsOf('/home/zz', '/home/z')[0].label).toBe('/');
    expect(crumbsOf('/', '/home/z')).toEqual([{ label: '/', path: '/' }]);
  });
  it('goes up one folder', () => {
    expect(parentOf('/home/z/code')).toBe('/home/z');
    expect(parentOf('/home')).toBe('/');
    expect(parentOf('/')).toBe('/');
  });
  it('writes sizes', () => {
    expect(sizeText(812)).toBe('812 B');
    expect(sizeText(35000)).toBe('34 KB');
    expect(sizeText(1.5 * 1024 ** 2)).toBe('1.5 MB');
  });
});

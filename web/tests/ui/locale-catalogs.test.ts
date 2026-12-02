import { describe, expect, it } from 'vitest';
import { installLocaleCatalogs } from '../../src/app/localeCatalogs';

describe('production locale catalogs', () => {
  it('installs the source catalogs under the locale codes understood by Rust', () => {
    const installed = new Map<string, Record<string, string>>();
    installLocaleCatalogs((locale, json) => installed.set(locale, JSON.parse(json)));
    expect([...installed.keys()].sort()).toEqual(['de', 'es', 'fr', 'ja', 'ko', 'pt-BR', 'vi', 'zh-CN', 'zh-TW']);
    for (const catalog of installed.values()) {
      expect(catalog['Adjust Color']).toEqual(expect.any(String));
    }
  });
});

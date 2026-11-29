const catalogs = import.meta.glob<string>('../../../crates/ref-core/locales/*.json', {
  query: '?raw',
  import: 'default',
  eager: true,
});

export function installLocaleCatalogs(install: (locale: string, json: string) => void): void {
  for (const [path, json] of Object.entries(catalogs)) {
    const locale = path.slice(path.lastIndexOf('/') + 1, -'.json'.length);
    install(locale, json);
  }
}

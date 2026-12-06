# Translations

The book is written in English in `docs/src/`. Translations live here as
gettext catalogs, one per language (`ru.po`), and are applied at build time
by the `gettext` preprocessor from
[mdbook-i18n-helpers](https://github.com/google/mdbook-i18n-helpers).

A paragraph without a translation, or whose English changed since it was
translated, shows up in English in the translated book. A translation can
fall behind, but it can't break the book.

## Tools

```bash
cargo install mdbook --version 0.5.4 --locked
cargo install mdbook-i18n-helpers --version 0.4.0 --locked
```

and gettext (`msgmerge`, `msgfmt`) from your package manager.

## After changing the English text

Extract the messages and merge them into each catalog, from `docs/`:

```bash
MDBOOK_OUTPUT='{"xgettext": {}}' mdbook build -d po
msgmerge --update --backup=none po/ru.po po/messages.pot
```

New paragraphs come in untranslated, changed ones are marked `fuzzy`.
Translate them in `po/ru.po`, with any PO editor or by hand, and remove the
`fuzzy` flag from the ones you have checked. `messages.pot` is generated;
don't commit it.

Keep Markdown as it is in the original: inline code, links and their
targets. Links to a heading of another page use that heading's translated
anchor, for example `rollback.md#фиксация-версии`.

## Previewing a translation

```bash
MDBOOK_BOOK__LANGUAGE=ru mdbook serve -d book/ru
```

## Adding a language

```bash
msginit -i po/messages.pot -l <code> -o po/<code>.po
```

then add it to the list in `theme/language-picker.js` and to the build in
`.github/workflows/docs.yml`.

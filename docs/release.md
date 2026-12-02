# Patch notes

The GitHub release body is what the Version section's Patch notes show, headings and lists included.

- Three sections: **New**, **Improved**, **Fixes**.
- For users only: leave out system changes (build, CI, refactors, internal docs).
- Most important items first. Each of those starts with a short **bold** sentence saying what
  the feature is generally about, followed by a few concise explanatory sentences in regular
  text.
- Other items: just concise explanatory sentences.

Example:

```markdown
## New

- **See where your RAM went.** The main window splits used memory by app, and the parts add
  up to the total. Background programs such as Android emulators get their own rows.
- The window remembers its size and position.

## Improved

- Memory numbers refresh without the list jumping around.

## Fixes

- Apps with several windows are no longer counted twice.
```

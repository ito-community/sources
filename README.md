# Ito Sources

Community-maintained source plugins for [Ito](https://github.com/AtiinLabs/Ito).

## Usage

In Ito, add this repository URL:

```
https://ito-community.github.io/sources
```

## Plugins

| Plugin | Type | Site |
|---|---|---|
| Anikoto | anime | anikototv.to |
| Asura Scans | manga | asurascans.com |
| Atsumaru | manga, novel | atsu.moe |
| Comix | manga | comix.to |
| FlameComics | manga, novel | flamecomics.xyz |
| HiAnime | anime | hianime.ms |
| LuaComics | manga | luacomic.org |
| MangaFire | manga | mangafire.to |
| ManhuaPlus | manga | manhuaplus.com |
| Novel Fire | novel | novelfire.net |
| NovelBin | novel | novelbin.xyz |
| RizzComic | manga | rizzfables.com |
| Temple Scan | manga | templetoons.com |
| Thunder Scans | manga | en-thunderscans.com |
| VioletScans | manga | violetmanga.com |
| Vortex Scans | manga | vortexscans.org |

Comix and MangaFire require Ito 1.8.0 or newer. Comix uses a verified version of the site's
browser client; if the site changes that client, update the source package rather than
bypassing its revision check. Site verification prompts still require user interaction.

Atsumaru requires Ito 1.5.1 or newer. Hosts with rich controls show grouped source settings,
searchable tag and genre selection, and per-search filters and sorting. Earlier hosts keep
the text-based settings and search preferences. Content, Discover and chapter preferences
are saved; per-search filters on rich hosts last only for the open source screen.
The maximum content rating starts at Safe, which also narrows tracker matching; relax it
if a title cannot be found. Ito has three content levels, so the site's Erotica and
Pornographic ratings both show as NSFW.

Temple Scan requires Ito 1.8.0 or newer. FlameComics, ManhuaPlus, NovelBin, RizzComic,
Thunder Scans and Vortex Scans require Ito 1.5.1 or newer. Paid and early-access chapters
are not opened; they show as locked when the site marks them in its chapter list.
Temple Scan reads the site directly; if the site asks for verification, Ito shows it once.

## Building

Requires Rust with the `wasm32-unknown-unknown` target and `ito-pkg`:

```sh
rustup target add wasm32-unknown-unknown
cargo install --locked --git https://github.com/AtiinLabs/ito-pkg \
  --rev a1c9319c0b5bd611a87d5eb4eaf2e16898320a7a
cd plugins/<name>
ito-pkg pack
```

Pushes to `main` that touch `plugins/` build every plugin, regenerate `index.json`, and deploy to GitHub Pages.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)

# Credits

## Scarlet

Celeste is a rewrite of **Scarlet**, written by **Vinyarion** of the
**Sybyline Network** and released under the MIT License. The structure
of the audit rendering, the moderation flows and the event handling all
follow Scarlet's design, and a great many of Celeste's source files are
ports of a specific Java file rather than original work.

This is a rewrite of their work, not a replacement of their authorship.
Scarlet's copyright and MIT licence notice is kept in full in
[`LICENSES/Scarlet-MIT.txt`](LICENSES/Scarlet-MIT.txt). It is also built
into Celeste itself: it is shown under **Help → Credits / About Celeste**
and saved next to Celeste's own licence in the data folder. The MIT
Licence applies to the parts of Celeste that come from Scarlet; Celeste's
own additions are under the PolyForm Shield licence in `LICENSE`.

Scarlet's logo is not included here and is not Celeste's. It belonged
to that project and was never ours to carry over.

## Maintainer

**KozyBlake** — <https://github.com/KozyBlake>

Celeste is developed largely with AI assistance. Features and fixes come
from KozyBlake and from community ideas, are implemented and reasoned
through with an AI pair, and are then reviewed and built by KozyBlake,
who maintains the project and is accountable for it. The AI is a tool,
not the maintainer.

## Contributors

Nobody yet. If you send a pull request and it is merged, your name goes
here — see [CONTRIBUTING.md](CONTRIBUTING.md).

## Testers

The people who ran the first beta and said what was wrong with it. If
you tested and would like to be named here, say so.

- [Fran560](https://vrchat.com/home/user/usr_60257903-b52a-463a-a48e-e188eb5b6947)
  reported the Intel Arc/Vulkan VRAM issue.
- [VRC Kmart](https://vrchat.com/home/group/grp_8c7c423b-cfab-40f5-a53a-a8431655826b)
  reported that Celeste would not start on a virtual machine with no
  usable GPU, which uncovered the missing software-rendering fallback.
- [NekoWhisperer](https://github.com/NekoWhisperer) ran Celeste on
  Windows for days at a time and tracked down why a long-running window
  grew to gigabytes of memory and started to lag. They compared fresh
  and long-running windows in Help → Diagnostics, tried DirectX 12
  against OpenGL, in Windows Sandbox and in WSL, and took the VMMap
  snapshots that showed the growth was graphics upload memory. That work
  led to the egui 0.38 update, and to the graphics and performance
  sections in Diagnostics.
- [The Witch Of Envy](https://github.com/thewitchofenvysatella)
  suggested that the mixed-letter name alert say which alphabet a name
  mixes in, which led to the alert reading out the name and its
  alphabet instead of a fixed warning.

## Artwork

- [CeleryDinoSauR](https://vrchat.com/home/user/usr_12af8628-8dbe-4396-89de-0c92cea53782)
  created the Celeste logo.

## Other

The Discord setup screenshots in `images/` are crops of Discord's own
developer dashboard.

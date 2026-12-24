Quill for Linux
===============

Quill needs a desktop with X11. With Wayland only its window works: paste a text
there and copy the result.

It needs a system from 2022 or later, for example Ubuntu 22.04, Debian 12 or
Fedora 36, and these packages. Most desktops have them already.

  Debian, Ubuntu: @DEPENDS@
  Fedora: gtk3 libayatana-appindicator-gtk3 openssl-libs fontconfig
  libxkbcommon-x11 libX11-xcb libXcursor libXi libglvnd-egl libglvnd-glx
  libwayland-client libwayland-egl

To try Quill, run ./quill in this folder.

To have it in the menu, run these commands in this folder. They change nothing
outside your home folder:

    mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons/hicolor/256x256/apps
    install -m 755 quill ~/.local/bin/quill
    install -m 644 quill.png ~/.local/share/icons/hicolor/256x256/apps/quill.png
    sed "s|^Exec=.*|Exec=\"$HOME/.local/bin/quill\"|" quill.desktop > ~/.local/share/applications/quill.desktop

To update, quit Quill (feather menu, Quit Quill) and do the same with the new
version. To remove Quill, delete these three files. Your settings and history
are in ~/.quill.

Help: https://github.com/mariesqu/Quill
Licence: LICENSE. The font Inter has its own: Inter-LICENSE.txt.

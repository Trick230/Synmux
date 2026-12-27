Synmux converts video with x264, x265, SVT-AV1 and the encoders of your graphics card.
Linux x64 with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later).

1. Extract the folder to a place you can write to, such as your home folder, and run ./synmux.
   It needs libxkbcommon, libxkbcommon-x11, fontconfig, a Vulkan driver, curl, tar, gzip and xz, which most
   desktops already have.
2. Open Settings (the gear) and click Install on the tools you want. FFmpeg and MKVToolNix are the
   ones to start with, then one encoder, such as x265. They are downloaded from their own sites.
3. Add your videos, choose the options and start.

synmux-cli does the same conversions from the command line: run "./synmux-cli --help".

Everything stays in this folder: the tools in "tools", your choices in settings.txt.
To move Synmux, copy the folder. To update it, replace synmux and synmux-cli. To remove it, delete the folder.

The licences are in "licenses". "share" holds the menu entry and the icon, for those who make packages.

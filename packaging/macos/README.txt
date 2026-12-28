Synmux converts video with x264, x265 and SVT-AV1.
A Mac with Apple silicon, macOS 15 or newer.

1. Drag Synmux to Applications.
2. Open it. The app is not signed by an Apple account, so the first start is refused: open System Settings,
   Privacy & Security, and click Open Anyway.
3. Open Settings (the gear) and click Install on the tools you want. FFmpeg and MKVToolNix are the
   ones to start with, then one encoder, such as x265. They are downloaded from their own sites or from
   the builds made for Synmux.
4. Add your videos, choose the options and start.

The command line does the same conversions:
  /Applications/Synmux.app/Contents/MacOS/synmux-cli --help

The tools and your settings are in ~/Library/Application Support/Synmux.
To update Synmux, replace the app. To remove it, delete the app and that folder.

The licences are inside the app, in Contents/Resources/licenses.

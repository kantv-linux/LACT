- ## LACT Flatpak is using light theme despite system settings
  
  LACT on its own respects the system theme, but Flatpak does not have integration for GTK4 theming: see [this issue](https://github.com/ilya-zlobintsev/LACT/issues/585#issuecomment-3068875175) for explanation links and workarounds.

  You can also set the `GTK_THEME=Adwaita:dark` env variable using a tool such as Flatseal to force the a specific theme.

- ## Fan speed is not shown on a laptop

  Fan monitoring might not be available on some laptops, because the fan is physically not connected through the GPU. This is a matter of hardware design, as the tool specifically queries the GPU for fans, and the system just doesn't have one.

- ## Some information is missing (VBIOS dump, display link speed, Intel GPU usage)

  These values live in debugfs (`/sys/kernel/debug/dri`), which is only readable by root on most systems. Everything else works as a normal user. Run the GUI from a root shell if you need those specific fields.

- ## Is there any telemetry or data upload?

  No. The tool never opens network connections. The only export is the manual
  debug snapshot, which is written locally to `/tmp` with owner-only permissions
  and only leaves your machine if you attach it to a report yourself.

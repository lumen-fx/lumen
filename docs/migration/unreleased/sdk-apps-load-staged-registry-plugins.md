# The C library no longer resolves registry compiler plugins itself

`lumen_app_new`, which is how a C++ or Python app starts, no longer resolves
an app's registry compiler plugins (`[[plugins]]` entries with a `version`
source) through `lpm`. It loads each one from a directory listed in the new
`LUMEN_PLUGIN_DIR` variable, then from the `plugins/` folder that `lumenc
package` stages beside the executable, and refuses a plugin found in
neither, naming it and the paths it probed.

This affects you if a C++ or Python app, or a program of your own that calls
`lumen_app_new`, declares a `version` plugin and starts without `lumenc`.

- A Python app run with `lumenc run` is unchanged: `lumenc run` resolves the
  plugins and sets `LUMEN_PLUGIN_DIR` for the script.
- A packaged app is unchanged: `lumenc package` stages the plugins.
- A script started as `python3 main.py`, or a C++ program you launch
  yourself (`lumenc run` builds a C++ app but does not start it), needs
  `LUMEN_PLUGIN_DIR` set to the directory holding the plugin's library, or
  the entry pointed at a built copy with a `path` source:

```toml
# before
[[plugins]]
name = "markdown"
version = "0.2"

# after, for a program started without lumenc
[[plugins]]
name = "markdown"
path = "plugins/markdown"
```

`path` plugins and apps that load a compiled `.lmna` are unchanged.

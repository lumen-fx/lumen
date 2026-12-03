# The C library loads registry compiler plugins only from a package

`lumen_app_new`, which is how a C++ or Python app starts, no longer resolves
an app's registry compiler plugins (`[[plugins]]` entries with a `version`
source) through `lpm`. It loads each one from the `plugins/` folder that
`lumenc package` stages beside the executable, and refuses a plugin with no
staged copy, naming it and the paths it probed.

This affects you if a C++ or Python app, or a program of your own that calls
`lumen_app_new`, declares a `version` plugin. Package the app with
`lumenc package` and run the package, or point the entry at a built copy with
a `path` source:

```toml
# before
[[plugins]]
name = "markdown"
version = "0.2"

# after, for a run from source
[[plugins]]
name = "markdown"
path = "plugins/markdown"
```

`path` plugins and apps that load a compiled `.lmna` are unchanged.

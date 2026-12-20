# configuration

Argonaut reads `Config.toml` from the platform configuration directory. Run `argo config --init` to create a default file and `argo config --path` to locate it.

The file may contain `[scaffold]` and `[build]` tables. Use only the keys listed below; unknown keys in the root or either table are errors, which helps catch misspelled settings.

## scaffold settings

- `template_path`: optional path to a C++ template file; defaults to no custom template.
- `short_name`: boolean that selects short problem codes when listening; provide it whenever `[scaffold]` is present.

## build settings

- `include_dirs`: array of include-directory paths; defaults to an empty array.
- `compiler`: compiler command; defaults to `g++`.
- `std`: C++ language standard year; defaults to `20`.
- `log_file`: whether compiler warnings and errors are saved; defaults to `false`.
- `pch`: whether precompiled-header caching is enabled; defaults to `false`.

Example:

```toml
[scaffold]
template_path = "~/cp/template.cpp"
short_name = true

[build]
include_dirs = ["~/cp/library"]
compiler = "g++"
std = 20
log_file = true
pch = false
```

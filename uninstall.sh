#!/usr/bin/env bash
# Remove earth-native; its textures stay unless --purge is given.
exec "$(dirname -- "${BASH_SOURCE[0]}")/install.sh" --uninstall "$@"

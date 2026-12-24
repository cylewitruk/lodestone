#!/bin/sh
# Asks for a lodestone search at each typed prompt, after the reminder in sessions whose SessionStart
# hook did not run (`lode hook prompt-submit`).
command -v lode >/dev/null 2>&1 || exit 0
exec lode hook prompt-submit

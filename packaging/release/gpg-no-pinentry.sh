#!/bin/sh
exec gpg --no-options --batch --no-tty --pinentry-mode error "$@"

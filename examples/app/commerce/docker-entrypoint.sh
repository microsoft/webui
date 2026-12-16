#!/bin/sh
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT license.

set -eu

# Usage: commerce-entrypoint.sh [--port <port>]
#
# Runs marketplace-api using the compiled Link CSS strategy.
# Default: --port 3000

PORT="${PORT:-3000}"

while [ $# -gt 0 ]; do
    case "$1" in
        --port) PORT="$2"; shift 2 ;;
        *)      echo "Unknown option: $1" >&2; exit 1 ;;
    esac
done

exec marketplace-api --port "${PORT}"

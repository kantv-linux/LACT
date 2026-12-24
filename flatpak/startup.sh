#!/bin/env bash
set -e

# Read-only mode: no system service is required, the GUI probes the GPU
# in-process. Just launch it.
exec lact "$@"

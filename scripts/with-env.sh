#!/bin/sh
# Usage: with-env.sh FILE COMMAND [ARGUMENT...]
#
# Runs COMMAND with the variables in FILE, if it exists, added to the environment.
# Values are literal: the shell must not expand, trim or run them, so that the
# service validates exactly what the file contains.
#
# Names must be upper case, which keeps them apart from this script's variables.

set -eu

file=$1
shift

if [ -f "$file" ]; then
	number=0
	while IFS= read -r line || [ -n "$line" ]; do
		number=$((number + 1))
		case $line in
			'' | '#'*) continue ;;
			*=*) name=${line%%=*} ;;
			*) name= ;;
		esac
		case $name in
			'' | [!ABCDEFGHIJKLMNOPQRSTUVWXYZ_]* | *[!ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_]*)
				# Leave the content out: it may be secret.
				echo "$file: line $number: must be a comment or NAME=value, with NAME in upper case" >&2
				exit 1
				;;
		esac
		export "$name=${line#*=}"
	done <"$file"
fi

exec "$@"

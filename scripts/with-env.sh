#!/bin/sh
# Usage: with-env.sh [--only NAMES] FILE COMMAND [ARGUMENT...]
#
# Runs COMMAND with the variables in FILE, if it exists, added to the environment.
# Values are literal: the shell must not expand, trim or run them, so that the
# service validates exactly what the file contains.
#
# With --only, variables that are not in NAMES, separated by spaces, are checked but not added.
#
# Names must be upper case, which keeps them apart from this script's variables.

set -eu

only=
if [ "$1" = --only ]; then
	only=" $2 "
	shift 2
fi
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
		case $only in
			'' | *" $name "*) export "$name=${line#*=}" ;;
		esac
	done <"$file"
fi

exec "$@"

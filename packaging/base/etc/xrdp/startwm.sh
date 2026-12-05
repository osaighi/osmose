#!/bin/sh
# Osmose : démarrage de la session xrdp (osmose-base, remplace /etc/xrdp/startwm.sh ;
# la version Debian est conservée sous /etc/xrdp/startwm.sh.distrib).
#
# PAM (pam_env) a déjà chargé /etc/environment et /etc/default/locale.

if test -r /etc/profile; then
	# shellcheck source=/dev/null
	. /etc/profile
fi

if test -r "$HOME/.profile"; then
	# shellcheck source=/dev/null
	. "$HOME/.profile"
fi

exec /usr/bin/osmose-session

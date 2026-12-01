#!/bin/sh
set -eu
Xvfb :71 -screen 0 1024x768x24 -nolisten tcp >/dev/null 2>&1 &
for i in $(seq 1 100); do xdpyinfo >/dev/null 2>&1 && break; sleep .1; done
exec libreoffice -env:UserInstallation=file:///tmp/fork-trial-profile --calc --norestore --nofirststartwizard '--accept=pipe,name=calc-checkpoint-writer;urp;StarOffice.ServiceManager' '--accept=socket,host=127.0.0.1,port=20191;urp;StarOffice.ServiceManager'

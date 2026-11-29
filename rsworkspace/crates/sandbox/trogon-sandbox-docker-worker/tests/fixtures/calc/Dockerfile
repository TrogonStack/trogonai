FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive DISPLAY=:71 HOME=/home/trial SAL_USE_VCLPLUGIN=gen
RUN apt-get -qq update && apt-get -qq install -y --no-install-recommends libreoffice-calc python3-uno xvfb x11-utils fonts-dejavu-core
RUN mkdir -p /home/trial /tmp/.X11-unix && chmod 1777 /tmp/.X11-unix && chown 1000:1000 /home/trial
COPY --chmod=0755 start-calc.sh /usr/local/bin/start-calc
USER 1000:1000
CMD ["/usr/local/bin/start-calc"]
COPY workbook.py /usr/local/share/calc/workbook.py

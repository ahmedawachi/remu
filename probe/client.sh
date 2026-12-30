Xvfb :1 -noreset -screen 0 2624x1000x24 2>/dev/null &
sleep 2
export DISPLAY=:1
xrandr --setmonitor '*main' 1600/423x900/238+1024+0 screen
xrandr --setmonitor left 1024/270x768/203+0+200 none
xrandr --listmonitors
xfreerdp3 /list:monitor
host=$(ip route show default | awk '{print $3}')
echo "host $host"
exec xfreerdp3 /v:$host /u:tester "/p:$PW" /cert:ignore /multimon:force /sound:sys:fake /network:lan

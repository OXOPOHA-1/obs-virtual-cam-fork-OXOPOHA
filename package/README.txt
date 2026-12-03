OBS Virtual Camera - manual installation
========================================

The setup program (OBS-VirtualCam-Setup-<version>.exe) does all of this for you.
Use this archive only if you want to copy the files yourself, for example into a portable OBS.

1. Close OBS Studio.

2. Unpack this archive into the OBS Studio folder (the one that contains "bin" and
   "obs-plugins"), keeping the folder structure. By default that is
   C:\Program Files\obs-studio

3. Open a terminal as Administrator and register the cameras (replace the path if OBS lives
   elsewhere). The number after /i: is how many cameras applications will see, 1 to 4:

   regsvr32 /n /i:1 "C:\Program Files\obs-studio\bin\64bit\obs-virtualsource.dll"
   C:\Windows\SysWOW64\regsvr32 /n /i:1 "C:\Program Files\obs-studio\bin\32bit\obs-virtualsource.dll"

   Add ",noaudio" (for example /i:1,noaudio) if you do not want the OBS-Audio device.

4. Start OBS Studio and open Tools -> VirtualCam.

To remove the cameras again:

   regsvr32 /u "C:\Program Files\obs-studio\bin\64bit\obs-virtualsource.dll"
   C:\Windows\SysWOW64\regsvr32 /u "C:\Program Files\obs-studio\bin\32bit\obs-virtualsource.dll"

and delete the files you copied in step 2.

Licence: GNU GPL v3, see LICENSE and NOTICE.
https://github.com/OXOPOHA-1/obs-virtual-cam-fork-OXOPOHA

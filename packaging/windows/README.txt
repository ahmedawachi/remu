Remu for Windows, without installing
====================================

Needs Windows 10 version 2004 (the May 2020 Update) or later, or Windows 11,
on a 64-bit Intel or AMD PC.

There is also an installer, Remu-Setup, and it is the better choice on a
computer of your own: it lets Remu through the firewall, puts it in the Start
menu, can start it when you sign in, and Remu then updates itself. This folder
is for a computer nothing may be installed on. Both use the same settings, so
if you install Remu later, your desk ID, saved desks and settings are already
there; delete this folder afterwards.

Move this folder somewhere permanent first - Documents, or C:\Tools - and run
remu.exe from there. Windows remembers the firewall decision below against the
exact path of the program, so running it from Downloads and moving it later
means being asked again.

First run: SmartScreen
----------------------
If this build is not signed, Windows says "Windows protected your PC" the
first time. Click "More info", then "Run anyway". It only asks once.

First session: the firewall
---------------------------
The first time a session starts, right after you click Accept, or right after
you connect to someone, Windows asks whether Remu may use the network. This
step decides whether the picture ever arrives.

On an administrator account: tick the network types Remu should work on
("Private networks", and "Public networks" if your office network is listed as
public), click "Allow access", and approve the administrator prompt that
follows. Do not click Cancel: Windows then blocks Remu without asking again.

On a standard account, Windows blocks Remu whatever you click, and an
administrator has to allow it once. In PowerShell run as administrator, with
the path to your copy of remu.exe:

  New-NetFirewallRule -DisplayName "Remu" -Direction Inbound -Action Allow `
    -Protocol UDP -Program "C:\Tools\Remu\remu.exe" -Profile Domain,Private

Add ",Public" to the profile list if Windows lists your network as public.

If Remu was blocked by mistake, the same administrator PowerShell removes every
rule Windows made for it, so the question comes back on the next session:

  Get-NetFirewallApplicationFilter -Program "*\remu.exe" |
    Get-NetFirewallRule | Remove-NetFirewallRule

A newer version
---------------
Remu says on its home screen when there is one. This copy does not replace
itself: download the new zip, quit Remu, and put the new files over the old
ones. The desk ID, saved desks and settings are not in this folder and stay.

Connecting
----------
Your nine-digit desk ID is the big number at the top of Remu's window. To reach
another desk, type its nine digits under "Connect to a desk" and press Connect.
Someone there has to accept, unless you were given that desk's password.

Windows needs no screen-recording or accessibility permission. Two limits:
Remu cannot type into windows running as administrator unless Remu itself was
started as administrator, and nobody can see or answer a UAC prompt remotely:
someone at the machine has to click it.

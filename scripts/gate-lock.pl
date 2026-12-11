#!/usr/bin/env perl
# One release gate per host: two at once share the host's Docker, caches and binaries, and on 2026-12-10 the
# second one's build rewrote a binary the first was running (ETXTBSY).
#   perl scripts/gate-lock.pl run <cmd...>   runs <cmd> holding the lock, or exits 75 when another gate holds it
#   perl scripts/gate-lock.pl probe          prints `gate-lock: free`, or exits 75 when it is held
#                                            (remote-host.sh gate-probe asks the test host)
# Perl, not flock(1): macOS has no flock(1), and perl's handle is close-on-exec, so a process the gate leaves
# behind cannot keep holding the lock.
use strict;
use warnings;
use Fcntl qw(:flock);
use File::Path qw(make_path);
use Cwd qw(getcwd);
use POSIX qw(strftime);

my $mode = shift // '';
die "usage: gate-lock.pl run <cmd...> | probe\n" unless ($mode eq 'run' && @ARGV) || $mode eq 'probe';

my $dir = $ENV{XDG_CACHE_HOME} || "$ENV{HOME}/.cache";
make_path($dir);
my $path = "$dir/hyprlayer-release-gate.lock";
open(my $lock, '+>>', $path) or die "✗ cannot open $path: $!\n";

unless (flock($lock, LOCK_EX | LOCK_NB)) {
  seek($lock, 0, 0);
  chomp(my $holder = do { local $/; <$lock> } // '');
  print STDERR "✗ another release gate is running on this host" . ($holder ? " ($holder)" : '') . ".\n",
    "  Wait for it to finish, then re-run. Lock: $path\n";
  exit 75;
}
if ($mode eq 'probe') { print "gate-lock: free\n"; exit 0 }

truncate($lock, 0);
select((select($lock), $| = 1)[0]);
print $lock "pid $$, since " . strftime('%Y-%m-%d %H:%M:%S', localtime) . ", in " . getcwd() . "\n";

system(@ARGV);
exit($? == -1 ? 127 : ($? & 127) ? 128 + ($? & 127) : $? >> 8);

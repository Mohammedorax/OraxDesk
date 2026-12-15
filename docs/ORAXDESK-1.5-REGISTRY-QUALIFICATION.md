# Windows first-picture check after registry update

15 December 2026 · Registry commit `d92d89f`

Each trial started a new viewer process and dialled the same remote device by
number. Times below are milliseconds from the connect action to first draw.
Application launch time is excluded. The viewer profile was reused between
runs. This check does not establish performance on a new installation.

| Trial | Viewer | Number lookup | Session confirmation | First draw |
| --- | --- | ---: | ---: | ---: |
| 1 | 1.5.0 development | 337 | 3201 | 4365 |
| 2 | 1.4.3 installed | — | — | 3097 |
| 3 | 1.4.3 installed | — | — | 2857 |
| 4 | 1.5.0 development | 275 | 2515 | 2942 |
| 5 | 1.5.0 development | 262 | 2517 | 2852 |
| 6 | 1.4.3 installed | — | — | 2825 |

All three development runs used a relay. Confirmation alone exceeded two
seconds in each. Median first draw was 2942 ms for development and 2857 ms
for the installed viewer. The builds have different optimization levels and
the sample is small. These runs cannot isolate a version effect.

The sub-2000 ms requirement remains unmet. Repeat with optimized builds and
record direct versus relay paths on both ends before changing the stable feed.

#!/bin/sh
# Stufe 0 der Performance-Messung (docs/plan-performance.md): Wand, CPU, Spitzen-RSS je Clip und Threadzahl.
# Aufruf: scripts/perf-stage0.sh BINARY AUSGABE.tsv RUNS CLIP...  (Umgebung: SPH, THREADS_LIST, EXTRA)
# Pro Clip und Threadzahl: RUNS+1 Laeufe, der erste (Seitencache) wird mit run=0 gekennzeichnet.
# Ausgabe (TSV): clip threads sph run wall user sys rss_kib loadavg_vor_lauf
# Auswertung: scripts/perf-stage0.sh --median AUSGABE.tsv
set -eu
if [ "${1:-}" = "--median" ]; then
  # Median ueber run>=1 je (clip, threads, sph); Spannweite min..max
  awk -F'\t' '$4>=1 { k=$1 FS $2 FS $3; n[k]++; w[k,n[k]]=$5; u[k,n[k]]=$6; s[k,n[k]]=$7; m[k,n[k]]=$8 }
  function med(a,k,c,   i,j,t,v){ for(i=1;i<=c;i++)v[i]=a[k,i]; for(i=1;i<=c;i++)for(j=i+1;j<=c;j++)if(v[j]<v[i]){t=v[i];v[i]=v[j];v[j]=t}; return v[int((c+1)/2)] }
  function mn(a,k,c,  i,r){r=a[k,1];for(i=2;i<=c;i++)if(a[k,i]<r)r=a[k,i];return r}
  function mx(a,k,c,  i,r){r=a[k,1];for(i=2;i<=c;i++)if(a[k,i]>r)r=a[k,i];return r}
  END { for (k in n) { c=n[k]; for(i=1;i<=c;i++) cpu[k,i]=u[k,i]+s[k,i];
      printf "%s\tn=%d\twall_med=%.2f [%.2f..%.2f]\tcpu_med=%.2f [%.2f..%.2f]\trss_MiB_max=%.0f\n", k, c, med(w,k,c), mn(w,k,c), mx(w,k,c), med(cpu,k,c), mn(cpu,k,c), mx(cpu,k,c), mx(m,k,c)/1024 } }' "$2" | sort
  exit 0
fi
bin=$1; out=$2; runs=$3; shift 3
sph=${SPH:-1}
tl=${THREADS_LIST:-1 2 4 6 default}
: > "$out"
for clip in "$@"; do
  for t in $tl; do
    topt=""; [ "$t" = default ] || topt="--threads $t"
    r=0
    while [ "$r" -le "$runs" ]; do
      load=$(cut -d' ' -f1 /proc/loadavg)
      # shellcheck disable=SC2086
      /usr/bin/time -f "%e\t%U\t%S\t%M" -o ${TMPDIR:-/tmp}/perf-stage0.$$ "$bin" $topt --seconds-per-hash "$sph" ${EXTRA:-} hash "$clip" >/dev/null
      printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$(basename "$clip")" "$t" "$sph" "$r" "$(cat ${TMPDIR:-/tmp}/perf-stage0.$$)" "$load" >> "$out"
      r=$((r + 1))
    done
  done
done
rm -f ${TMPDIR:-/tmp}/perf-stage0.$$

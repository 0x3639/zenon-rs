// Only a marker: it keeps these files out of the packages of tools/go-oracle. The driver uses
// go-zenon-v1's internal packages, so ../build.sh compiles it inside an export of that module.
module execdiff-driver

go 1.26

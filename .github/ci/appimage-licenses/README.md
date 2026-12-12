# AppImage 运行时许可与源码

Linux AppImage 内嵌 [type2-runtime 20251108](https://github.com/AppImage/type2-runtime/tree/20251108)。构建与静态链接入口见[依赖脚本](https://github.com/AppImage/type2-runtime/blob/20251108/scripts/common/install-dependencies.sh)、[Alpine 3.21 镜像定义](https://github.com/AppImage/type2-runtime/blob/20251108/scripts/docker/Dockerfile)与 [Makefile](https://github.com/AppImage/type2-runtime/blob/20251108/src/runtime/Makefile)。

| 组件 | 许可文本和源码 |
| --- | --- |
| AppImage type2-runtime | [20251108 源码与 MIT 许可](https://github.com/AppImage/type2-runtime/tree/20251108) |
| libfuse | [3.15.0 源码及 LGPL-2.1](https://github.com/libfuse/libfuse/tree/fuse-3.15.0)，运行时构建使用 [mount.c 补丁](https://github.com/AppImage/type2-runtime/blob/20251108/patches/libfuse/mount.c.diff) |
| squashfuse | [0.5.2 源码及 BSD-2-Clause](https://github.com/vasi/squashfuse/tree/0.5.2) |
| musl | [1.2.5 源码镜像及 COPYRIGHT](https://github.com/ifduyue/musl/tree/v1.2.5)，[Alpine 3.21 构建清单](https://gitlab.alpinelinux.org/alpine/aports/-/tree/3.21-stable/main/musl) |
| zstd | [1.5.6 源码及 BSD-3-Clause](https://github.com/facebook/zstd/tree/v1.5.6)，[Alpine 3.21 构建清单](https://gitlab.alpinelinux.org/alpine/aports/-/tree/3.21-stable/main/zstd) |
| zlib | [1.3.1 源码及 zlib 许可](https://github.com/madler/zlib/tree/v1.3.1)，[Alpine 3.21 构建清单](https://gitlab.alpinelinux.org/alpine/aports/-/tree/3.21-stable/main/zlib) |
| mimalloc | [2.1.7 源码及 MIT 许可](https://github.com/microsoft/mimalloc/tree/v2.1.7)，[Alpine 3.21 构建清单](https://gitlab.alpinelinux.org/alpine/aports/-/tree/3.21-stable/community/mimalloc) |

libfuse 与 squashfuse 的版本由运行时构建脚本锁定。musl、zstd、zlib、mimalloc 的 Alpine 软件包修订由构建镜像解析，随包文本来自表中所列上游版本。

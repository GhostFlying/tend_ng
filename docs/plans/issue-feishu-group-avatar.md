# Issue 飞书关联群默认头像

Tend 主动创建私有群时采用原 Tend 的 512 × 512 可圆裁切图标。将固定版本的 PNG 嵌入 Server，由建群所用的 bot profile 经现有 CLI 监督进程上传，随后在原建群请求中设置返回的 image_key。绑定已有群只执行现有群检查。 [头像原件](https://github.com/GhostFlying/tend/blob/e274e95b803573f5b677885fb9ac2072c2694c1f/web/public/icons/icon-maskable-512.png)

每次实际发起建群请求时上传一次，避免在 Server 重启或 CLI profile 更换应用后复用另一应用的图片。上传失败或缺少图片回执时按飞书默认头像创建。创建请求一直使用同一绑定 ID 派生的 UUID 及原群主；同步和重复受理沿用原绑定。

在开发容器运行关联群端到端 fixture，检查收到的 PNG、上传类型、bot profile、建群头像、绑定已有群和重复请求的副作用次数。模拟丢失建群回执后重启及上传失败，检查原 UUID 去重和默认头像回退。用本机飞书 CLI 的 schema 和 dry-run 核对 multipart 参数。

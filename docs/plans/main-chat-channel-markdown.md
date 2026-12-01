# 主 Chat 私聊里的 Markdown

#219 的合入报告在 Web 里有强调、行内代码和两个命名链接。Telegram、飞书私聊应直接渲染同一份公开正文，引用、附件、消息回执与批准仍对应原消息。

采用 Telegram Bot API 的 rich_message.markdown 和飞书 post 消息的独立 md 节点。发送与编辑共用内容格式。按内容边界拆分长消息；原生文件继续通过现有附件接口投递。私有图片只使用已登记的原件。

在开发容器中用隔离 Server 和模拟 Bot API/飞书 CLI 验证实际出站请求，覆盖 #219 格式、普通正文、特殊字符、超长代码/段落、引用、按钮、附件和更新既有消息。生产正式验证只对既有消息及其回执进行有授权的核对。

[Telegram 富文本](https://core.telegram.org/bots/api#rich-message-formatting-options) · [飞书消息内容](https://open.feishu.cn/document/server-docs/im-v1/message-content-description/create_json)

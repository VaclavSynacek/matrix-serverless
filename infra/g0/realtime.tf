resource "aws_appsync_api" "probe" {
  name = "matrix-g0-events"
  event_config {
    auth_provider { auth_type = "AWS_IAM" }
    connection_auth_mode { auth_type = "AWS_IAM" }
    default_publish_auth_mode { auth_type = "AWS_IAM" }
    default_subscribe_auth_mode { auth_type = "AWS_IAM" }
  }
}
resource "aws_appsync_channel_namespace" "probe" {
  api_id = aws_appsync_api.probe.api_id
  name   = "matrix"
}
resource "aws_iam_role_policy" "realtime" {
  role = aws_iam_role.web.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [
    { Effect = "Allow", Action = ["appsync:EventConnect"], Resource = aws_appsync_api.probe.api_arn },
    { Effect = "Allow", Action = ["appsync:EventSubscribe"], Resource = "${aws_appsync_api.probe.api_arn}/channelNamespace/matrix" }
  ] })
}
output "events_dns" { value = aws_appsync_api.probe.dns }

# Preserve the previous tested G0 artifact as an explicit rollback revision.
resource "aws_lambdaweb_function_revision" "rollback" {
  function_name = aws_lambdaweb_function.probe.function_name
  build_config {
    code_config {
      s3_object {
        bucket     = "matrix-g0-runtime-123456789012"
        key        = "native/c89f8e9a446ab06335cfeccc139eb4605f8d3c09a8bc7532fa0ad4b9fd3e18a9.zip"
        version_id = "UErEx546qvrzEfNwVyWqtRd_LGlvsCw7"
      }
    }
    runtime_config { runtime = "nodejs26.x" }
  }
  service_config {
    execution_role_arn              = aws_iam_role.web.arn
    timeout_seconds                 = 120
    max_concurrency_per_environment = 64
    environment_variables = {
      APPSYNC_HTTP_HOST     = aws_appsync_api.probe.dns["HTTP"]
      APPSYNC_REALTIME_HOST = aws_appsync_api.probe.dns["REALTIME"]
    }
  }
}
variable "use_rollback" { default = false }

module "edge" {
  source          = "../modules/edge"
  name            = "matrix-g0-web"
  comment         = "Disposable Matrix G0 native listener"
  function_arn    = aws_lambdaweb_function.probe.arn
  endpoint_arn    = aws_lambdaweb_function_endpoint.probe.arn
  endpoint_domain = aws_lambdaweb_function_endpoint.probe.domain_name
}

moved {
  from = aws_cloudfront_origin_access_control.probe
  to   = module.edge.aws_cloudfront_origin_access_control.matrix
}

moved {
  from = aws_cloudfront_distribution.probe
  to   = module.edge.aws_cloudfront_distribution.matrix
}

moved {
  from = aws_lambdaweb_resource_policy.edge
  to   = module.edge.aws_lambdaweb_resource_policy.matrix
}

output "public_url" { value = "https://${module.edge.distribution.domain_name}" }

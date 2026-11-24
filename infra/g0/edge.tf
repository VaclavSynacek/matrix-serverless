resource "aws_cloudfront_origin_access_control" "probe" {
  name                              = "matrix-g0-web"
  origin_access_control_origin_type = "lambda"
  signing_behavior                  = "always-amz-auth"
  signing_protocol                  = "sigv4"
}
resource "aws_cloudfront_distribution" "probe" {
  enabled     = true
  comment     = "Disposable Matrix G0 native listener"
  price_class = "PriceClass_100"
  origin {
    domain_name              = aws_lambdaweb_function_endpoint.probe.domain_name
    origin_id                = "native"
    origin_access_control_id = aws_cloudfront_origin_access_control.probe.id
    custom_origin_config {
      http_port              = 80
      https_port             = 443
      origin_protocol_policy = "https-only"
      origin_ssl_protocols   = ["TLSv1.2"]
      origin_read_timeout    = 60
    }
  }
  default_cache_behavior {
    target_origin_id       = "native"
    viewer_protocol_policy = "https-only"
    allowed_methods        = ["GET", "HEAD", "OPTIONS", "PUT", "POST", "PATCH", "DELETE"]
    cached_methods         = ["GET", "HEAD"]
    min_ttl                = 0
    default_ttl            = 0
    max_ttl                = 0
    forwarded_values {
      query_string = true
      headers      = ["Authorization", "Content-Type", "Origin", "Access-Control-Request-Method", "Access-Control-Request-Headers"]
      cookies { forward = "none" }
    }
  }
  restrictions {
    geo_restriction { restriction_type = "none" }
  }
  viewer_certificate { cloudfront_default_certificate = true }
}
resource "aws_lambdaweb_resource_policy" "edge" {
  resource_arn = aws_lambdaweb_function.probe.arn
  policy = jsonencode({ Version = "2012-10-17", Statement = [{
    Sid       = "CloudFrontOnly", Effect = "Allow", Principal = { Service = "cloudfront.amazonaws.com" },
    Action    = "lambda:InvokeWebFunctionEndpoint", Resource = aws_lambdaweb_function_endpoint.probe.arn,
    Condition = { StringEquals = { "AWS:SourceArn" = aws_cloudfront_distribution.probe.arn } }
  }] })
}
output "public_url" { value = "https://${aws_cloudfront_distribution.probe.domain_name}" }
